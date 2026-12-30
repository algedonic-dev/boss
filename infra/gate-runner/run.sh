#!/usr/bin/env bash
# gate-runner/run.sh — one gate, one Job, and a verdict it LEAVES.
#
# WHY THIS EXISTS. On 2026-08-22/23 gates ran as tmux trees inside the
# boss-dev pod and died four different deaths, none their own fault:
# a converge replaced the pod (twice), container limits made exec
# scopes reap the tmux server, a shared 100Gi target filled and turned
# "No space left on device" into fake code failures, and a cold
# container's first webServer boot mass-failed a mocked suite in 20s.
# Each death was reconstructed from journals after a human asked "how
# are we looking". This script is the other shape: a Kubernetes Job
# with its own clone, its own disk, a database sidecar, and a receipt
# the gate-run packet ends up carrying — so the SoR knows the verdict
# without anyone grepping a pod.
#
# WHO WRITES THAT RECEIPT TO THE PACKET (backlog 934ccad1; design
# bdc60b65, question gate-verdict, decided 2026-10-06). Not this script,
# once the manifest says so. This pod runs a car's branch, so it must
# never hold the estate machine token (design c395e62c), and it used to
# write its own verdict with none — refused, and every verdict lost, the
# day the machine door enforces. Handed GATE_VERDICT_CARRIER=pod-log it
# makes NO request to the jobs API: it leaves the receipt in its log and
# the conductor records it (the "verdict carrier" block below). Handed
# nothing — a manifest rendered from a branch cut before that landed,
# whose Job carries no carrier label, so nobody would record for it — it
# reports for itself exactly as before (the "report-back" block).
#
# Runs inside the boss-ci image (see gate-runner.yaml). Required env:
#   GATE_BRANCH        branch to gate (fetched from the forge)
#   GATE_RUN_JOB_ID    the gate-run packet this run answers
# Optional:
#   GATE_MODE          "--auto" for scoped gates, empty for full
#   GATE_VERDICT_CARRIER  "pod-log": leave the verdict, write nothing
#   FORGE_URL          default: forge-repository data in the script ConfigMap,
#                      derived from infra/estate/estate.toml (8456a6cc)
#   JOBS_API           default http://10.20.0.34:7900 (old layout only)
set -euo pipefail

# --- runner timeline (begin) ---
# WHERE THE TIME WENT BEFORE THE CHECKS (backlog d777b20a). Green car
# gates went from a median 6.0 minutes (W38) to 34.6 (W41), measured
# over 3,535 gate-runs on 2026-10-15, and the record could not say how
# much of that was the queue, this runner's setup or the checks: the
# packet keeps `launched_at` and the receipt each check's seconds, but
# this script's own start, its seed copy, its seed-order walk and the
# rest went to stdout only, and the runtime evidence's `runner-start`
# sample is taken after all of them, with intervals that are relative.
# So each phase stamps the UTC instant it begins, here first, and the
# receipt summary turns the marks into `timeline` (runner_started_at,
# every phase's start and seconds, setup_s, ended_at). A clock that
# cannot be read leaves that mark with no instant, and the receipt says
# null for the phases it bounds: it never fails the run, and it is
# never a zero. The seed REFRESH is not here: it runs after the verdict
# is left, in the seed-refresh container whose own record the conductor
# keeps as `seed_maintenance`.
SETUP_MARKS=""
setup_mark() { # <the phase that begins now>
    local at
    at=$(date -u +%Y-%m-%dT%H:%M:%S.%3NZ 2>/dev/null) || at=""
    SETUP_MARKS+="$1=$at "
}
setup_mark prepare
# --- runner timeline (end) ---

# --- forge repository (begin) ---
if [ -z "${FORGE_URL:-}" ]; then
    FORGE_URL=$(cat "${GATE_FORGE_REPOSITORY_FILE:-/repo-script/forge-repository}") \
        || { echo 'gate-runner: cannot read the declared forge repository from the script ConfigMap' >&2; exit 78; }
    [ -n "$FORGE_URL" ] \
        || { echo 'gate-runner: the declared forge repository is empty' >&2; exit 78; }
fi
# --- forge repository (end) ---
JOBS_API="${JOBS_API:-http://10.20.0.34:7900}"
ACTOR='{"id":"automation:gate-runner","role":"platform-admin","access_tier":"operator"}'

# --- runner provenance (begin) ---
# WHICH SCRIPT IS RUNNING, read off the script itself (backlog e3100bc8,
# design 1d7a1669). This file reached the pod one of three ways: straight
# from ConfigMap gate-runner-script, which the forge converge rewrites
# from MAIN (`configmap` - so a car that changes this file was, until the
# converge after it landed, gated by the old one); from bootstrap.sh,
# fetched at the sha being gated (`branch`); or from bootstrap.sh's
# fallback to main's copy (`main-fallback`, with the reason). Both ride
# the receipt, with the sha256 of the bytes bash is reading, so which
# script ran is read from the record, never inferred from an absent key.
# GATE_SHA, when the bootstrap set it, is the commit to gate (the "gated
# sha" block below). All four are taken into shell variables and exported
# to nothing: the branch's gate.sh and every test it runs are children
# of this script, and none of them is the runner.
RUNNER_SOURCE="${GATE_RUNNER_SOURCE:-configmap}"
RUNNER_FALLBACK_REASON="${GATE_RUNNER_FALLBACK_REASON:-}"
RUNNER_SHA256=$(sha256sum "${BASH_SOURCE[0]}" 2>/dev/null | cut -d' ' -f1) || RUNNER_SHA256=""
GATE_SHA="${GATE_SHA:-}"
export -n GATE_SHA GATE_RUNNER_SOURCE GATE_RUNNER_FALLBACK_REASON GATE_RUNNER_SHA256
# --- runner provenance (end) ---

# --- report-back (begin) ---
# THE REPORT RETRIES, because the system of record rolls.
#
# This used to be one call. A gate ends 10-40 minutes after it starts,
# the SoR Recreate-rolls for 30-90s on every train converge, and every
# merge now converges within a minute of landing - so any gate whose
# last minute overlapped a roll made its single report into a dark API,
# printed a WARN, and exited 0. Four greens were lost that way on the
# night of 2026-09-07 (backlog 23188cc5), each re-proven by hand at ~10
# minutes of cluster time. The verdict existed the whole time, in this
# pod's log; nothing was retrying the one call that mattered.
#
# So: `report` is a loop over `report_once`, sleeping GATE_REPORT_BACKOFF
# between attempts (~5 minutes in all, several times a roll), and it
# tells the two failure shapes apart. NOBODY ANSWERED (connection
# refused, timeout, empty reply, 5xx) is a roll and is retried. A REFUSAL
# (any other 4xx, or a step-selection disagreement) is about the write
# itself - a frozen step, a packet this runner does not understand - and
# retrying it for five minutes would only delay the terminal-packet
# branch below. Every attempt is logged, so a reader of the Job log sees
# the roll the runner rode out.
#
# The block is bracketed so boss-testing's gate_runner_report_retry test
# can lift it verbatim and run it against a stub SoR; the pod receives
# exactly one file, so the code cannot live anywhere else.
GATE_REPORT_BACKOFF="${GATE_REPORT_BACKOFF:-5 10 20 30 45 60 60 60}"

# THE REPORT-BACK RECORDS ITS OWN STORY, on the receipt the packet keeps.
#
# Everything the loop below knows about the roll it rode out - how many
# attempts, how many seconds, whether the system of record went dark at
# all - it prints to the pod log, and the pod log is reaped with the Job.
# The packet, which is the record, said only "green". During train #282's
# converge two gates reported cleanly across a dark SoR and there is no
# record anywhere that it happened.
#
# §Diagnosis: "an alarm that reports through its subject dies with it".
# The runner cannot report an outage THROUGH the API that is out - but
# it can carry its own account inside the payload it finally lands, so
# the outage is visible afterwards instead of only while it is happening.
# These three are set by `report` and read by `report_once` at the moment
# of the write, because the story is only true as of the attempt making
# it.
REPORT_ATTEMPT=1
REPORT_WAITED=0
REPORT_UNREACHABLE=false

# Did curl fail because nobody answered? (6 resolve, 7 refused, 28 timed
# out, 35 TLS, 52 empty reply, 55 send, 56 recv.) Those are what a roll
# looks like from a client.
report_transient_curl() { case "$1" in 6|7|28|35|52|55|56) return 0 ;; *) return 1 ;; esac; }

# One attempt. Exit 0 recorded; 75 nobody answered (retry); 1 refused.
report_once() { # verdict, note
    local rc out code body step_id
    # The reporting step is selected by its spec KEY, never its
    # rendered title: the title is prose a registry edit may change
    # on purpose, and matching it kept one fact in two places with
    # nothing holding them together (48bed517 - the old selector
    # grepped for "Record"). `spec_slug` is the same key advancement
    # pairs steps by, exposed on every materialized step row.
    # Exactly one match or refuse LOUDLY: zero means the protocol and
    # this runner disagree, two means the report would land somewhere
    # arbitrary - either way the disagreement goes to the Job log and
    # the packet goes overdue, which is the alarm this rig already
    # defines; silence is the only wrong answer.
    rc=0
    out=$(curl -s --max-time 20 -w '\n%{http_code}' -H "x-boss-user: $ACTOR" \
        "$JOBS_API/api/jobs/$GATE_RUN_JOB_ID") || rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "gate-runner: report: GET packet failed (curl exit $rc)"
        report_transient_curl "$rc" && return 75
        return 1
    fi
    code=${out##*$'\n'}; body=${out%$'\n'*}
    case "$code" in
        2??) ;;
        5??|000) echo "gate-runner: report: GET packet answered HTTP $code"; return 75 ;;
        *) echo "gate-runner: report: GET packet answered HTTP $code"; return 1 ;;
    esac
    local picked step_status stored_verdict
    picked=$(printf '%s' "$body" | python3 -c '
import sys, json
j = json.load(sys.stdin)
j = j.get("data", j)
hits = [s for s in j["steps"] if s.get("spec_slug") == "record-verdict"]
if len(hits) != 1:
    sys.stderr.write(
        "gate-runner: expected exactly one record-verdict step, found %d"
        " (slugs: %s) - the gate-run protocol and this runner disagree\n"
        % (len(hits), [s.get("spec_slug") for s in j["steps"]]))
    sys.exit(1)
s = hits[0]
v = (s.get("metadata") or {}).get("verdict")
print("%s %s %s" % (s["id"], s.get("status") or "-", v if isinstance(v, str) and v else "-"))') || return 1
    read -r step_id step_status stored_verdict <<<"$picked"
    # A RETRY AFTER A WRITE THAT LANDED. A timeout can hide a completion
    # the SoR did record; the next attempt then finds the step terminal,
    # and the merge door below refuses a terminal step outright (the PUT
    # had an idempotent re-send carve-out; the merge door has none). If
    # the step already carries THIS verdict the report is done, and
    # saying so is the truth. A terminal step carrying anything else
    # falls through to the merge, whose 409 is the loud refusal a frozen
    # step is owed (cf0021ae).
    case "$step_status" in
        completed|skipped)
            if [ "$stored_verdict" = "$1" ]; then
                echo "gate-runner: report: record-verdict step is already $step_status and already carries verdict $1 - nothing to write"
                return 0
            fi ;;
    esac
    # A PER-INVOCATION file, not a fixed /tmp path: the block is lifted
    # verbatim by boss-testing's gate_runner_report_retry and run
    # concurrently there, where a shared name is a race that empties one
    # test's payload under another.
    local payload
    payload=$(mktemp) || return 1
    python3 - "$1" "$2" "$REPORT_ATTEMPT" "$REPORT_WAITED" "$REPORT_UNREACHABLE" <<'PY' > "$payload"
import json, sys
verdict, receipt, attempt, waited, unreachable = sys.argv[1:6]
# The receipt is a JSON STRING on the step (the encoding every reader
# already parses). Annotate it as an object and re-serialize, so the
# report-back's own story rides WITH the gate's findings rather than
# beside them - one document, one parse, and a reader that only wants
# the verdict is unaffected. A receipt that will not parse is passed
# through untouched: an unreadable receipt is evidence too, and wrapping
# it would destroy the only copy.
try:
    body = json.loads(receipt)
    if not isinstance(body, dict):
        raise ValueError("receipt is not an object")
    body["report"] = {"attempts": int(attempt), "waited_s": int(waited),
                      "sor_unreachable": unreachable == "true"}
    body.setdefault("runtime_evidence", {"state": "unavailable",
                    "collection_errors": ["runner ended before source collector was available"]})
    receipt = json.dumps(body, separators=(",", ":"))
except Exception:
    pass
print(json.dumps({"verdict": verdict, "receipt": receipt}))
PY
    # TWO WRITES: THE KEYS THROUGH THE MERGE DOOR, THEN THE STATUS ALONE.
    #
    # This was one PUT of {status, metadata: {verdict, receipt}} with no
    # read before it. The step PUT REPLACES metadata wholesale, and the
    # registry materializes keys onto every step at admission
    # (metadata_defaults, authority_role, station, audience, claimable),
    # so that body silently shed every key the runner did not think to
    # send - on every gate verdict (backlog e39a9d2a, correction
    # 2026-09-23). The server is to REFUSE such a body in that item's
    # last car, and a runner still sending it then would stop every gate
    # from reporting. PATCH .../steps/{id}/metadata merges against the
    # row as it stands, in one transaction, so it cannot race; the PUT
    # that follows carries nothing to drop.
    #
    # ORDER IS LOAD-BEARING: a step's required-at-done fields are
    # validated when it flips to completed, so the verdict must be on
    # the row before the PUT arrives. A merge that lands followed by a
    # PUT that meets a roll is retried whole by `report`: the second
    # merge rewrites the same two keys, carrying the later attempt's
    # story, which is the one that is true.
    report_write PATCH "$payload" \
        "$JOBS_API/api/jobs/$GATE_RUN_JOB_ID/steps/$step_id/metadata" "merge verdict" \
        || { rc=$?; rm -f "$payload"; return "$rc"; }
    printf '%s' '{"status":"completed"}' > "$payload"
    # A COMPLETION THAT LOST THE STEP RACE IS SENT ONCE MORE (backlog
    # 2a6d0b86). The step PUT refuses, 409 code STEP_CHANGED_CODE, a write
    # whose read another write moved before it landed (car 88123ae0) -
    # where it used to answer success and erase that write. The refusal
    # means nothing was written, and this body is status-only, so it
    # carries nothing that can be stale: the same body goes once more,
    # as boss dispatch's briefed completion does. A second loss, or any
    # other refusal, stands - refused by name, never looped. Before
    # this, the one 409 refused the report outright and the conductor
    # closed the gate-run `lost` over a real green or red.
    local url="$JOBS_API/api/jobs/$GATE_RUN_JOB_ID/steps/$step_id"
    rc=0
    report_write PUT "$payload" "$url" "PUT completion" || rc=$?
    if [ "$rc" -eq 76 ]; then
        echo "gate-runner: report: PUT completion lost the step race to another write - nothing was written; sending the same status-only body once more"
        rc=0
        report_write PUT "$payload" "$url" "PUT completion (resent)" || rc=$?
        if [ "$rc" -eq 76 ]; then
            echo "gate-runner: report: PUT completion lost the step race twice - refused in the server's words above, not resent again"
            rc=1
        fi
    fi
    rm -f "$payload"
    return "$rc"
}

# The `code` the step PUT's 409 carries when the row moved between the
# handler's read and its write (car 88123ae0) - the one refusal a resend
# answers (above). The runner matches the CODE, never the `error` words,
# which are a person's and free to move (backlog 2aa2b19e: the words
# were copied here byte for byte and went stale when the compare widened
# to the whole row). Its definition is
# boss_jobs::step_metadata_write::STEP_CHANGED_CODE; boss-testing's
# the_step_race_is_matched_by_its_code holds this line to it by name.
STEP_CHANGED_CODE='step_changed'

# DELETE AFTER ONE RELEASE (the review of car 24eb9471). The words a
# server from before the code answered the same race with, and nothing
# else: while a jobs API that predates the code can still be what this
# runner reports to, those exact words are the race too. Its definition
# is boss_jobs::step_metadata_write::STEP_CHANGED_ERROR_BEFORE_THE_CODE,
# which carries the same deletion note; the same pin holds this line to
# it by name.
STEP_CHANGED_WORDS_BEFORE_THE_CODE='step changed while this write was computed — its metadata is no longer what the write read, so writing it would erase the other write'

# Is this response body the step-race refusal - an object whose `code`
# is STEP_CHANGED_CODE, or (for one release) whose `error` is exactly
# the old words? The words are compared as BYTES: os.fsencode undoes
# whatever the locale did to argv, so the em dash cannot make an exact
# match miss.
report_step_changed() { # response body file
    python3 - "$1" "$STEP_CHANGED_CODE" "$STEP_CHANGED_WORDS_BEFORE_THE_CODE" <<'PY'
import json, os, sys
try:
    with open(sys.argv[1], encoding="utf-8") as f:
        said = json.load(f)
except Exception:
    sys.exit(1)
if not isinstance(said, dict):
    sys.exit(1)
code, err = said.get("code"), said.get("error")
old = isinstance(err, str) and err.encode("utf-8") == os.fsencode(sys.argv[3])
sys.exit(0 if code == sys.argv[2] or old else 1)
PY
}

# One report write, classified the way every report write is: 0 landed,
# 75 nobody answered (a roll - retry), 76 the step PUT lost the race to
# another write and wrote nothing (resend once), 1 refused (about the
# write itself). A refusal prints the server's words beside its status:
# a bare "HTTP 409" sent the reader of the Job log to the API to find
# out which refusal it was.
report_write() { # method, body file, url, label
    local rc=0 out said
    said=$(mktemp) || return 1
    out=$(curl -s --max-time 20 -o "$said" -w '%{http_code}' -X "$1" \
        -H "x-boss-user: $ACTOR" -H "Content-Type: application/json" \
        -d @"$2" "$3") || rc=$?
    if [ "$rc" -ne 0 ]; then
        rm -f "$said"
        echo "gate-runner: report: $4 failed (curl exit $rc)"
        report_transient_curl "$rc" && return 75
        return 1
    fi
    case "$out" in
        2??) rm -f "$said"; return 0 ;;
        5??|000) rm -f "$said"; echo "gate-runner: report: $4 answered HTTP $out"; return 75 ;;
    esac
    echo "gate-runner: report: $4 answered HTTP $out: $(head -c 2000 "$said" | tr '\n' ' ')"
    rc=1
    if [ "$out" = 409 ] && report_step_changed "$said"; then rc=76; fi
    rm -f "$said"
    return "$rc"
}

report() { # verdict, note
    local attempt=0 rc delay t0=$SECONDS
    REPORT_UNREACHABLE=false
    for delay in $GATE_REPORT_BACKOFF end; do
        attempt=$((attempt + 1))
        REPORT_ATTEMPT=$attempt
        REPORT_WAITED=$((SECONDS - t0))
        rc=0
        report_once "$1" "$2" || rc=$?
        if [ "$rc" -eq 0 ]; then
            echo "gate-runner: verdict $1 recorded on packet $GATE_RUN_JOB_ID (attempt $attempt, $((SECONDS - t0))s)"
            return 0
        fi
        if [ "$rc" -ne 75 ]; then
            echo "gate-runner: report attempt $attempt refused outright - not a roll, not retrying"
            return 1
        fi
        # 75 is "nobody answered", which is the roll. Latch it: the
        # attempt that eventually LANDS is the one carrying the story,
        # and what it has to say is that the SoR was dark for a while -
        # not that it was reachable at the moment of the write.
        REPORT_UNREACHABLE=true
        if [ "$delay" = end ]; then
            echo "gate-runner: report attempt $attempt could not reach the system of record - out of retries after $((SECONDS - t0))s"
            return 1
        fi
        echo "gate-runner: report attempt $attempt could not reach the system of record - retrying in ${delay}s (a deploy rolls it for ~30-90s)"
        sleep "$delay"
    done
}
# --- report-back (end) ---

# --- raw-runtime retention (begin) ---
RUNTIME_RAW_RETAINED=false
retain_runtime_raw() {
    [ "$RUNTIME_RAW_RETAINED" = true ] && return 0
    local helper=/gate-target/repo/infra/gate-runner/runtime-evidence.py
    if [ ! -f "$helper" ]; then
        echo 'gate-runtime-raw: unavailable: collector has not been cloned; no raw journal retained'
        RUNTIME_RAW_RETAINED=true
        return 0
    fi
    if python3 "$helper" retain "${BOSS_GATE_RUNTIME_EVIDENCE:-/gate-target/runtime-evidence.jsonl}" "${RECEIPT:-/gate-target/receipt.json}"; then
        RUNTIME_RAW_RETAINED=true
    else
        echo 'gate-runtime-raw: unavailable: retention failed; workspace cleanup will discard unretained bytes'
    fi
    return 0
}
# --- raw-runtime retention (end) ---

# --- gate-log retention (begin) ---
# GATE.LOG IS FRAMED WHOLE BEFORE ANYTHING REDUCES IT (backlog 7c49bd38;
# design 5a274e7c car 1, decided 2026-11-13). The failure-detail extractor
# below keeps failure blocks, a 300-line tail per failed check and a
# 24,000-character excerpt, and the EXIT trap then deletes gate.log with
# the workspace: a reduction before storing, the only copy thrown away
# (CLAUDE.md §Diagnosis, "Quiet is not free"). Train dc3f2ee7's outer log
# held none of the trace records its source emitted, because only the
# replay reached stdout. So the collector writes gate.log to this pod's
# stdout as ordered, hashed, gzipped `gate-runner-log:` frames and one
# `gate-runner: log-end v1` trailer, and binds the same facts into the
# receipt as `log_retention.gate_log` - before the receipt is left, so
# the record the conductor takes already names the log's hash. Over the
# collector's 4 MiB gzip bound the frames hold a prefix and the trailer
# says `partial` beside the whole's size and hash; nothing is dropped
# quietly. The runner holds no token, so storing the frames durably is
# the conductor's (car 2); until then they live as long as the pod log.
#
# NEVER FATAL, NEVER SILENT. A collector that is absent, or too old to
# know `retain-log`, or that dies, leaves an `unavailable` trailer with
# the reason, and the run goes on to deliver its verdict.
retain_gate_log() { # <gate.log> <receipt>
    local helper=/gate-target/repo/infra/gate-runner/runtime-evidence.py why
    if [ ! -f "$helper" ]; then
        why='the collector has not been cloned'
    elif python3 "$helper" retain-log "$1" "$2"; then
        return 0
    else
        why='the collector failed (its own line is above); gate.log was not framed'
    fi
    printf 'gate-runner: log-end v1 job=%s stream=gate.log bytes=- sha256=- kept_bytes=- kept_sha256=- gz_bytes=- gz_sha256=- frames=0 state=unavailable reason=%s\n' \
        "${NATIVE_JOB_NAME:--}" "$why"
    return 0
}
# --- gate-log retention (end) ---

# --- verdict carrier (begin) ---
# THE RUNNER LEAVES ITS VERDICT; IT DOES NOT WRITE IT (backlog 934ccad1;
# design bdc60b65, question gate-verdict, decided 2026-10-06).
#
# THE CARRIER IS THIS POD'S OWN STDOUT, in two lines: the receipt whole
# on one (`gate-runner: receipt <json>`), and on the next a trailer
# stating the Job this pod belongs to, the verdict word, the payload's
# byte count and its sha256. A reader of a log cannot tell a whole line
# from a cut one; the trailer is how it can. Not the gate volume: every
# gate mounts /gate-runs read-write, so a file there could be another
# branch's work (5e77f216), where no other pod can write this stdout.
#
# AND THE TRAILER, AGAIN, IN THE TERMINATION MESSAGE. The kubelet keeps
# what the container wrote to /dev/termination-log (4096 bytes - room
# for the trailer, never for the receipt, which measured 65 KB at the
# median) and publishes it only once the container has ENDED. The
# conductor (boss-cli train/carried_verdict.rs, `named_frame`) records
# nothing until then, and takes the frame that message names - not the
# first frame in the log, which a line printed before this one used to
# decide (review 7e5356f7). It is written here, at the frame, not at
# exit: a container killed in the seed refresh after its checks all
# passed still ended on its verdict (cf0021ae). Its tests lift this
# block and read what it leaves, so the two cannot move apart.
#
# WHAT THIS DOES NOT BUY, SAID PLAINLY. The checks run in this container
# under this uid, so branch code can write the log and that file as
# this script does, and needs neither: infra/gate.sh is the branch's
# own and can write a green receipt. The frame says WHOLE and WHICH
# RUN, never HONEST.
#
# AND WHAT IT NARROWS, AND WHEN (review 47319ee7, S1) - the machine door
# decides that, not this script:
#   - before this layout, and today while the door only REPORTS: a gate
#     pod, with no token, can PATCH and PUT the verdict step of ANY open
#     gate-run, its own included;
#   - with this layout and the door still reporting: exactly the same.
#     This script stopped making those writes; nothing stops branch
#     code in this pod from making them;
#   - once the door ENFORCES: a tokenless pod's write is refused, so a
#     gate pod can lie only about its own packet (the Job's label, which
#     the launcher wrote and this pod cannot change), through its own
#     frame. This layout is what makes enforcing survivable; enforcing
#     is what narrows the forgery.
#
# ASKED OF THE MANIFEST, NOT ASSUMED. The script is the cluster's
# ConfigMap and the manifest is the launcher's tree, so the two move
# apart: a branch cut before the label landed renders a Job the
# conductor does not read. Only GATE_VERDICT_CARRIER=pod-log - which the
# manifest sets beside that label, one value, pinned together by
# boss-testing's the_gate_runner_leaves_its_verdict_and_writes_nothing -
# stops the report. Any other value is the old layout.
GATE_VERDICT_CARRIER="${GATE_VERDICT_CARRIER:-}"
GATE_TERMINATION_LOG="${GATE_TERMINATION_LOG:-/dev/termination-log}"
# THE LAYOUT IS THIS SCRIPT'S TO KNOW, NOT ITS CHILDREN'S. The manifest
# hands the variable to the container, so every process in the pod
# inherited it - the branch's gate.sh, and every test that gate runs.
# Gate-run 5d576fba went red on it: a test that lifts this very block
# ran it as a carrier because the pod said so, and wrote a `lost`
# trailer naming the real Job into the real termination message. The
# two names are kept as shell variables and exported to nothing.
export -n GATE_VERDICT_CARRIER GATE_TERMINATION_LOG
carried() { [ "$GATE_VERDICT_CARRIER" = pod-log ]; }

# THE JUDGED-INIT LAYOUT (backlog 3e2c8ddc; design b4bf8bba, approved
# 2026-10-16). The manifest that runs this script as an INIT container,
# with seed-refresh.sh as the regular container after it, says so with
# GATE_LAYOUT=judged-init. Then a green ENDS on its verdict: it leaves
# its seed decision as one line for the helper and does not refresh or
# empty its workspace, because the conductor reads a verdict only from a
# container that has ended and the helper does both after it. Any other
# value - every manifest rendered before that layout - is the old one,
# which refreshes and cleans here, before the end, as it always did. It
# is the carried layout's alone: a runner that reports for itself has no
# end to hurry. Kept from the children for the carrier's reason above.
GATE_LAYOUT="${GATE_LAYOUT:-}"
export -n GATE_LAYOUT
judged_init() { carried && [ "$GATE_LAYOUT" = judged-init ]; }
# Set by THIS script, never read from a file a branch could write, once
# the handoff is left: then the workspace belongs to the helper.
HANDED_OFF=0

# The two lines, and - carried - the second of them as the termination
# message. All builtins but the digest, so a 500 KB receipt never meets
# the 128 KB one argv string may weigh (the old report's own ceiling).
# A message that cannot be written is SAID and is not fatal: the frame
# is already in the log, and the conductor settles a container that
# ended with no message `lost`, by name.
leave_verdict() { # <verdict> <one-line receipt>
    local trailer
    trailer=$(printf 'gate-runner: receipt-end v1 job=%s verdict=%s bytes=%s sha256=%s' \
        "${NATIVE_JOB_NAME:-}" "$1" "$(printf '%s' "$2" | wc -c | tr -d ' ')" \
        "$(printf '%s' "$2" | sha256sum | cut -d' ' -f1)")
    echo "gate-runner: receipt $2"
    echo "$trailer"
    if carried; then
        if ! { printf '%s\n' "$trailer" > "$GATE_TERMINATION_LOG"; } 2>/dev/null; then
            echo "gate-runner: WARN: the termination message could not be written to $GATE_TERMINATION_LOG - the conductor reads the verdict it names, so this run will be settled lost; the receipt above is the copy"
        fi
    fi
    return 0
}

# The receipt of a run that ended BEFORE its checks - it died, or it
# refused to start - as the one-line object the frame carries: the
# verdict word, the reason under the key its readers already read
# (`refused_because` for a refusal, `error` for a death), and the head
# when there was one.
# A run that dies AFTER the seed cache roots were looked at carries what
# the look found, as `seed_refusals` (review f545c047 of car 041ba501,
# backlog cb78e618): the download caches block's SEED_REFUSALS, three
# words per refused root, once SEED_ROOTS_CHECKED says the check finished
# or the list holds a refusal — a planted root the runner could not
# replace dies HERE, and dropping the list then is the one time it
# matters most, since that root kills every gate after it. Before the
# check there is no key, as on the summary path. The words ride after
# --args, so a planted link's text stays one field.
early_receipt() { # <verdict> <key> <why>
    jq -nc --arg v "$1" --arg k "$2" --arg w "$3" --arg h "${HEAD_SHA:-}" \
        --arg rs "${RUNNER_SOURCE:-}" --arg rh "${RUNNER_SHA256:-}" \
        --arg checked "${SEED_ROOTS_CHECKED:-}" \
        '$ARGS.positional as $r
         | {verdict: $v, head: $h} + {($k): $w}
         + (if $rs == "" then {} else {runner_source: $rs, runner_sha256: $rh} end)
         + (if $checked == "yes" or ($r | length) > 0
            then {seed_refusals: [range(0; ($r | length) - 2; 3) as $i
                  | {path: $r[$i], found: $r[$i + 1],
                     changed_at: (if $r[$i + 2] == "" then null else $r[$i + 2] end)}]}
            else {} end)' \
        --args ${SEED_REFUSALS[@]+"${SEED_REFUSALS[@]}"} 2>/dev/null \
        || printf '{"verdict":"%s"}' "$1"
}

# Such an end, delivered: left in the log when carried, reported by the
# old layout. Never fatal - the run is ending either way.
settle_early() { # <verdict> <the old layout's receipt> <the carried receipt>
    if carried; then
        leave_verdict "$1" "$3"
    else
        report "$1" "$2" || true
    fi
}
# --- verdict carrier (end) ---

# The run itself is guarded so ANY failure below still leaves `lost`
# with the reason, rather than leaving the packet to go overdue.
fail_lost() { retain_runtime_raw; settle_early lost "runner died before a receipt: $1" "$(early_receipt lost error "runner died before a receipt: $1")" || true; exit 1; }
trap 'fail_lost "line $LINENO"' ERR

# One job, one branch, one PRIVATE disk. /gate-target is a per-run
# emptyDir now: born empty with the pod, dead with it. The wipe
# discipline that used to live here as three rm -rf lines — stale
# target (disk-filling, manufactured failures), stale clone
# ("destination path already exists"), stale receipt (nearly credited
# one branch with another's pass on 2026-08-25) — is structural: there
# is nothing from a previous run to wipe, and no other run can ever
# see this workspace. That structural isolation is what makes
# CONCURRENT gates safe (packet 28de3845); the 2026-08-24 crossed
# receipts needed a shared disk to happen on.
#
# The receipt now dies with the pod, deliberately. Its surviving
# copies are the packet (the record) and this pod's stdout — the
# `gate-runner: receipt` line below, which `kubectl logs` serves for
# ttlSecondsAfterFinished after the Job ends.
#
# /gate-seed is the one shared surface left: the warm target snapshot
# + the crate cache, on the PVC that used to BE the workspace. Reads
# and writes of it are flock-disciplined below.
#
# SINCE 2026-09-30 (backlog 52ea56ac) /gate-target is not an emptyDir
# but this pod's OWN directory of the gate claim on w-1's second NVMe
# (`runs/<pod name>`, gate-runner.yaml), because it must share the
# seed's filesystem for the seeding copy to stay a reflink. No other
# gate mounts it as ITS workspace, so no two gates share a workspace
# path and the crossed-receipts shape stays impossible. But every gate
# also mounts the runs directory read-write at /gate-runs (for the sweep
# below and the proof marker), so a gate's code CAN reach another run's
# workspace: isolation is by convention there, not by structure (review
# 0b9c02f1, F2; the structural fix is 5e77f216). And a directory does
# not die with its pod, which the emptyDir did. So this script
# does it: it holds a SHARED flock on /gate-target/.alive for its whole
# life (fd 8, inherited by everything it runs, released only when the
# pod's processes are gone), empties its workspace on exit, and at
# start sweeps the directories of runs that died without exiting (an
# activeDeadlineSeconds kill, an eviction, w-1 resetting).
#
# THE LAYOUT IS DECLARED, NOT INFERRED (review 635317c5, C1/C2). The
# manifest sets GATE_DISK=required beside the claim mount, and only
# then does this script empty /gate-target at exit, sweep, and guard.
# Inferring the layout from which paths happen to be mounted was how
# an earlier version of this paragraph came to call the exit harmless
# under "the OLD manifest": it is not under the OLDEST one, whose
# /gate-target is the shared PVC with the persistent `cargo/` crate
# cache the skew guard below deliberately keeps. The lock itself is
# harmless everywhere (one small file), so it is taken unconditionally.
SEED=/gate-seed
SEED_LOCK="$SEED/.seed.lock"
mkdir -p /gate-target
exec 8>>/gate-target/.alive
flock -s 8
empty_workspace() {
    # A green on the judged-init layout has handed its workspace to the
    # seed-refresh container, which copies the target out of it and then
    # empties it (seed-refresh.sh): emptying it here would delay the
    # verdict by the delete and leave the helper nothing to copy.
    if [ "$HANDED_OFF" = 1 ]; then return 0; fi
    find /gate-target -mindepth 1 -delete 2>/dev/null || true
}

# --- gate-disk guard (begin) ---
# A GATE ON THE INSTALL DISK REFUSES; IT DOES NOT RUN (review a79746c6,
# finding 1). Once the gate volume has ever mounted, its mountpoint
# /var/mnt/gate stays on EPHEMERAL as an empty directory, so a boot
# without the disk (dead, unenumerated, a selector that matches nothing)
# leaves a path the local PV mounts without complaint. Every gate would
# then write its seed and its workspace onto the install disk — xfs,
# reflinks, green — and nothing would evict, because writes through a PV
# are not the pod's ephemeral storage: /var fills beside Longhorn's
# replicas, silently. So before writing anything the runner compares
# DEVICES: /gate-target on the same one as the pod's /etc/hosts (a
# kubelet-made file under /var/lib/kubelet/pods, on EPHEMERAL) refuses,
# and so does a seed and workspace on two devices (the seeding copy
# would be a full rewrite, not a reflink).
#
# ARMED DELIBERATELY, AND POSITIVE (review 635317c5, C1 and C3). It is
# keyed on GATE_DISK=required, which the manifest sets beside the claim
# mount — not on /gate-runs happening to be mounted, which a later car
# could drop and so disarm the guard with every test green. The gate
# layout mounted WITHOUT the key refuses too. And "not EPHEMERAL" is
# only a negative: any third filesystem would pass it. So the disk must
# also carry /gate-runs/.gate-volume, the marker the proof Job writes
# once it has shown the claim is the gate disk (its device, not
# EPHEMERAL's). The empty EPHEMERAL fallback directory never carries
# it. A replaced or reformatted gate disk carries no marker either, and
# gates refuse until the proof is run again, which is intended. With
# neither the key nor /gate-runs, this is the OLD manifest, on
# EPHEMERAL by design, and it passes untouched.
#
# THE WORKSPACE IS THIS POD'S OWN DIRECTORY (review 0b9c02f1, F3). Last,
# the workspace must be the same inode on the same device as
# <runs dir>/$POD_NAME. That ties the marker to the workspace: a
# /gate-runs from the gate disk beside a /gate-target from another
# volume refuses. It also catches a dropped or renamed POD_NAME, which
# the kubelet would leave as a literal `$(POD_NAME)` directory shared by
# every pod — the 2026-08-24 crossed-receipts shape that `boss gate`'s
# discriminator cannot see, because it reads only the manifest's text.
# Prints the reason and returns 1 to refuse.
#
# A SHARED-SCRATCH HOST ASSERTS THE OPPOSITE DEVICE (design f0a10a23 D2,
# car 4; backlog 739d417d). GATE_DISK=shared-scratch is a gate host whose
# claim is a directory on the node's own EPHEMERAL, shared with builds —
# w-4's /var/local/gate, David's option A of 2026-12-09 ~01:05Z — so there
# EPHEMERAL is not a missing disk but the declared one, and the claim on
# ANY OTHER device refuses: a w-4 gate never lands on a different disk
# unnoticed. The rest holds as for a gate drive: the proof marker (an
# emptyDir or any unproven directory is on EPHEMERAL too, so the device
# alone cannot tell it from the host's gate directory), POD_NAME, seed
# and workspace on one filesystem (the reflink), and the workspace this
# pod's own runs/$POD_NAME. The disk is shared, so such a gate also
# starts only above its host row's floor: gate_scratch_floor below.
gate_disk_guard() { # <GATE_DISK> <runs dir> <seed> <workspace> <a file on EPHEMERAL> <POD_NAME>
    local d_s d_t d_e own ws
    if [ "$1" != required ] && [ "$1" != shared-scratch ]; then
        if [ -d "$2" ]; then
            echo "REFUSED: $2 is mounted (the gate-volume layout) but GATE_DISK is '${1}', not 'required' or 'shared-scratch' — the manifest mounts a gate claim without arming this guard"
            return 1
        fi
        return 0
    fi
    if [ ! -d "$2" ]; then
        echo "REFUSED: GATE_DISK=$1 but $2 is not mounted — the runner is not on the gate-volume layout it declares"
        return 1
    fi
    if [ ! -f "$2/.gate-volume" ]; then
        echo "REFUSED: $2/.gate-volume is absent — nothing has proven this is the gate disk (GATE_DISK=$1; run the gate-volume proof Job, backlog 52ea56ac)"
        return 1
    fi
    if [ -z "${6:-}" ]; then
        echo "REFUSED: POD_NAME is not set — the workspace's own directory (runs/\$(POD_NAME)) cannot be named, and the kubelet would share one literal directory between every pod"
        return 1
    fi
    d_s=$(stat -c %d "$3" 2>/dev/null || true)
    d_t=$(stat -c %d "$4" 2>/dev/null || true)
    d_e=$(stat -c %d "$5" 2>/dev/null || true)
    if [ -z "$d_s" ] || [ -z "$d_t" ] || [ -z "$d_e" ]; then
        echo "REFUSED: could not read the device of $3, $4 or $5 — the gate cannot tell which disk it would write"
        return 1
    fi
    if [ "$d_s" != "$d_t" ]; then
        echo "REFUSED: $3 (device $d_s) and $4 (device $d_t) are on different filesystems — the gate volume is not one mount, and the seeding copy could not be a reflink"
        return 1
    fi
    if [ "$1" = shared-scratch ]; then
        if [ "$d_t" != "$d_e" ]; then
            echo "REFUSED: GATE_DISK=shared-scratch but $4 (device $d_t) is not on $5's filesystem (device $d_e), the pod's EPHEMERAL — a shared-scratch gate directory lives on the node's scratch filesystem, and this claim is some other disk"
            return 1
        fi
    elif [ "$d_t" = "$d_e" ]; then
        echo "REFUSED: $4 is on the same filesystem as $5 (device $d_t), which is the pod's EPHEMERAL — the gate volume is not mounted on this node, and this gate would write its seed and workspace to the install disk"
        return 1
    fi
    ws=$(stat -c %d:%i "$4" 2>/dev/null || true)
    own=$(stat -c %d:%i "$2/$6" 2>/dev/null || true)
    if [ -z "$ws" ] || [ "$ws" != "$own" ]; then
        echo "REFUSED: $4 (${ws:-unreadable}) is not this pod's own directory $2/$6 (${own:-absent}) — the workspace is not the marked gate disk's runs/\$(POD_NAME)"
        return 1
    fi
    return 0
}

# THE SHARED-SCRATCH FLOOR (design f0a10a23 D4, car 4). A gate on a disk
# shared with builds starts only while that filesystem has at least
# <min_free_gb> GiB plus <keep_free_pct> percent of the disk free, so a
# gate cannot push the node into disk pressure (the kubelet would evict
# builders) or below Longhorn's scheduling floor. Both numbers are the
# host row's `min_free_gb` and `keep_free_pct` (infra/platform/stations/
# gates.toml, judged by the seed loader), carried here by the Job's env;
# this script holds no default of its own (backlog 33fbff95), so a value
# missing or malformed refuses rather than guessing. Prints the reason
# and returns 1 to refuse.
# SIZING (review 04c0bcca F5): the floor is judged ONCE, here, against
# the free space before this gate writes anything, and every bay on the
# host reads the same pre-write figure. So it keeps the node out of disk
# pressure only when min_free_gb covers the host's bays times one gate's
# own growth on the disk (car 4's own gate wrote 78 GB to its target
# device in `test build`) on top of the room the builds need; the row
# that sets w-4's values (car 5, d20e2f1f) sizes them by that rule.
# AT MOST TEN DIGITS (review 097ecdd5 F2): bash arithmetic is 64-bit and
# wraps silently, so a min_free_gb of 2^43 or more made the GiB-to-KiB
# product negative and the floor passed every disk — a malformed value
# failing OPEN. The seed loader bounds the row to u32 (ten digits), so
# only a hand-set Job env reaches this; it refuses before the arithmetic.
gate_scratch_floor() { # <min_free_gb> <keep_free_pct> <a path on the claim>
    local size avail need
    case "${1:-}" in
        '' | *[!0-9]* | ???????????*)
            echo "REFUSED: GATE_DISK=shared-scratch but the host row's min_free_gb reached the runner as '${1:-}', not a whole number of GiB of at most ten digits — the floor of a disk shared with builds has no value to judge against"
            return 1
            ;;
    esac
    case "${2:-}" in
        '' | *[!0-9]* | ???????????*)
            echo "REFUSED: GATE_DISK=shared-scratch but the host row's keep_free_pct reached the runner as '${2:-}', not a whole percent of at most ten digits — the floor of a disk shared with builds has no value to judge against"
            return 1
            ;;
    esac
    if [ "$2" -ge 100 ]; then
        echo "REFUSED: the host row's keep_free_pct is $2; no disk is ever that free"
        return 1
    fi
    size=$(df -Pk "$3" 2>/dev/null | awk 'NR == 2 {print $2}' || true)
    avail=$(df -Pk "$3" 2>/dev/null | awk 'NR == 2 {print $4}' || true)
    case "${size:-x}${avail:-x}" in
        *[!0-9]*)
            echo "REFUSED: could not read the size and free space of $3 — the gate cannot tell whether the shared disk has room"
            return 1
            ;;
    esac
    need=$((10#$1 * 1048576 + size * 10#$2 / 100))
    if [ "$avail" -lt "$need" ]; then
        echo "REFUSED: $3 has $((avail / 1048576)) GiB free of $((size / 1048576)) GiB, under this host's floor of $((need / 1048576)) GiB (min_free_gb $1 plus keep_free_pct $2 of the disk) — a gate here would crowd the builds it shares the disk with; this gate is refused; re-gate when the disk has room (design f0a10a23 D4)"
        return 1
    fi
    return 0
}
# --- gate-disk guard (end) ---
if ! GATE_DISK_REFUSAL=$(gate_disk_guard "${GATE_DISK:-}" /gate-runs /gate-seed /gate-target /etc/hosts "${POD_NAME:-}"); then
    echo "=================================================================="
    echo "gate-runner: $GATE_DISK_REFUSAL"
    echo "gate-runner: check the node: talosctl get volumestatus u-gate (backlog 52ea56ac)"
    echo "=================================================================="
    # THE REFUSAL SHAPE, not prose (review 0b9c02f1, F1): the receipt
    # gate.sh's disk floor and gate.rs's launch refusals write, so
    # train_gate::standing and `boss gate --wait` read the reason
    # rather than "no reason recorded".
    GATE_DISK_RECEIPT=$(jq -nc --arg w "gate disk: $GATE_DISK_REFUSAL" '{verdict:"refused",refused_because:$w}')
    settle_early refused "$GATE_DISK_RECEIPT" "$GATE_DISK_RECEIPT" || true
    exit 2
fi
# Only on a declared gate-volume layout — a gate drive (required) or a
# shared-scratch directory — and only once the guard has passed: the
# workspace is then this pod's own directory of the claim, and emptying
# it at exit is what an emptyDir did by dying.
if [ "${GATE_DISK:-}" = required ] || [ "${GATE_DISK:-}" = shared-scratch ]; then
    trap 'retain_runtime_raw; empty_workspace' EXIT
fi

# --- workspace-sweep (begin) ---
# A dead run's directory is removed only when BOTH hold: nothing in it
# moved for an hour — which spares the seconds between the kubelet
# making a new pod's directory and its run.sh taking the lock, and a
# run under a script older than the lock, whose gate.log still grows —
# and an EXCLUSIVE flock on its .alive succeeds, which no live run
# allows. The rm runs inside that lock. Pod names are never reused, so
# a swept directory can never be one a new gate is about to adopt.
sweep_dead_workspaces() { # <runs dir> <this pod's own name>
    local runs="$1" own="$2" d n=0
    if [ ! -d "$runs" ]; then return 0; fi
    for d in "$runs"/*; do
        if [ ! -d "$d" ] || [ "${d##*/}" = "$own" ]; then continue; fi
        if [ -n "$(find "$d" -maxdepth 1 -mmin -60 -print -quit 2>/dev/null)" ]; then continue; fi
        if ( flock -x -n 9 && rm -rf "$d" ) 9>>"$d/.alive" 2>/dev/null; then
            n=$((n + 1))
        fi
    done
    echo "gate-runner: swept $n dead gate workspace(s) from $runs"
}
# --- workspace-sweep (end) ---
sweep_dead_workspaces /gate-runs "${POD_NAME:-}"
# A shared-scratch host's gate (car 4 of design f0a10a23): its floor is
# judged before this gate writes anything of its own, refused in the
# device guard's receipt shape. AFTER THE SWEEP (review 097ecdd5 F1):
# the sweep is the only reclaimer of a dead run's runs/<pod>, so a floor
# judged before it counted a killed gate's workspace (car 4's own gate
# wrote 78 GB) as used, refused, never swept — and every later gate on
# the host refused the same way until a hand deletion on the node. The
# sweep removes only directories idle an hour and unlockable, and writes
# nothing of this run's. The EXIT trap above is already armed, so a
# refused gate still empties its own workspace on the way out.
if [ "${GATE_DISK:-}" = shared-scratch ]; then
    if ! GATE_DISK_REFUSAL=$(gate_scratch_floor "${GATE_HOST_MIN_FREE_GB:-}" "${GATE_HOST_KEEP_FREE_PCT:-}" /gate-runs); then
        echo "=================================================================="
        echo "gate-runner: $GATE_DISK_REFUSAL"
        echo "=================================================================="
        GATE_DISK_RECEIPT=$(jq -nc --arg w "gate disk: $GATE_DISK_REFUSAL" '{verdict:"refused",refused_because:$w}')
        settle_early refused "$GATE_DISK_RECEIPT" "$GATE_DISK_RECEIPT" || true
        exit 2
    fi
fi
# Which filesystem this run's I/O lands on, on every run's log: the
# workspace and the seed must be ONE (a reflink cannot cross two), and
# on w-1 that is the gate disk, not the install disk's /var.
df -Pk /gate-target /gate-seed 2>/dev/null | sed 's/^/gate-runner: disk /' || true

# SKEW GUARD, the other direction: under an OLD manifest (no /gate-seed
# mount) this pod's /gate-target is still the shared PVC, which
# persists between runs. For exactly that case the old wipe-per-run
# discipline comes back — without it the clone refuses a non-empty
# destination and cross-branch targets overfill the 120Gi volume (the
# three incidents the old rm lines were written for). /gate-target/cargo
# is deliberately NOT wiped: on the old shape it is the persistent
# crate cache, and wiping it would resurrect the crc32fast class.
if [ ! -d "$SEED" ]; then
    rm -rf /gate-target/target /gate-target/repo
    rm -f /gate-target/receipt.json
fi

# SEED THE TARGET from the warm snapshot. The math this replaces: a
# cold workspace build writes ~74G of target/ and costs 20+ minutes of
# compile (measured; boss-dev.yaml Q1). The seed copy moves the same
# bytes at disk speed — minutes, not tens of minutes — and cargo then
# rebuilds only the workspace crates, which is the ~14-minute warm
# gate this rig is known for. The copy runs under a SHARED flock:
# many seeding readers may overlap freely, but none may overlap the
# refresher rewriting the snapshot (exclusive lock, seed-refresh.sh)
# — a half-rewritten seed under a reader is how you get
# corrupt rlibs beneath fresh-looking fingerprints, a red that is
# nobody's code. On any failure or a 15-minute lock timeout, fall
# back to a cold build: slow and correct.
#
# THE COPY RUNS BEFORE THE CLONE, and the order is the correctness
# property, not tidiness (backlog 646c0ade). `cp -a` keeps the seed's
# mtimes, and cargo trusts an artifact that is not older than its
# sources — so a seeded artifact NEWER than a cloned file is reused, and
# the run links the seeding run's build of that crate (main's tree or a
# train's, not this branch's): a false green, the gate-side twin of the
# wt-cargo wrong binary (1150c518). The copy used to run after the
# clone, and the order held only by timing: a reader that cloned and
# then waited on the shared lock while a refresh held the exclusive one
# copied the NEW seed, whose newest artifact was one svelte-check older
# than the refresh. Triage run 4814939a read 60 pods on 2026-09-28 and
# found every run clone-newer — by 2.6 s at the worst pairing of the
# measured extremes (svelte-check 14 s at its fastest; clone to lock
# 11.4 s at its slowest). Here, every seeded artifact was written
# before the seed was installed, which is before this copy, which is
# before every file the clone writes: clone-newer by construction,
# whatever any duration does. seed_target reads nothing the clone
# makes. `seed_order_json` below measures the order after the checkout
# and the receipt carries it, so it is read on every gate-run packet
# rather than believed.
#
# THE SEED IS LOOKED FOR INSIDE THE LOCK (backlog ae39a328). The
# refresher deletes $SEED/target under its exclusive lock and renames
# the new one into place before letting go, so a `-d` test made before
# taking the shared lock can land in that window, see no seed, and
# build cold. Triage run c221e11e read 236 gate pods (2026-09-27/28): 2
# went cold, exactly the two whose start fell inside a refresh. Tested
# inside the lock, a reader blocked behind a refresh copies the seed it
# just installed; `.seed-head` is read in the same hold, so the head
# reported is the head copied. The cold cost in the message is that
# triage's measurement, one branch against itself: 11.3 min cold, 7.7
# warm.
mkdir -p /gate-target/target
seed_target() { # <destination target dir>
    local t0=$SECONDS rc=0 head
    # --reflink=auto: on one filesystem (the seed is a local PV on the
    # build node's xfs since 5b3dabb5) this shares extents and writes
    # only metadata; anywhere else it falls back to a plain copy. The
    # timing line below is the measurement either way. Exit 3 is "no
    # seed", distinct from flock's timeout and cp's failure (both 1).
    head=$( ( flock -s -w 900 9 || exit 1
              [ -d "$SEED/target" ] || exit 3
              cp -a --reflink=auto "$SEED/target/." "$1/" || exit 1
              cat "$SEED/.seed-head" 2>/dev/null || echo '<unrecorded>'
            ) 9>>"$SEED_LOCK" ) || rc=$?
    # SEED_COPY is what the copy did, for the receipt's `timeline`.
    case $rc in
        0) SEED_COPY="seeded $head"
           echo "gate-runner: target seeded from head $head in $((SECONDS - t0))s" ;;
        3) SEED_COPY=no-seed
           echo "gate-runner: no warm seed at $SEED/target — cold build (~4 min extra, measured 2026-09-28)" ;;
        *) SEED_COPY=failed
           echo "gate-runner: seed copy failed or lock timed out after $((SECONDS - t0))s — cold build instead"
           rm -rf "$1"
           mkdir -p "$1" ;;
    esac
}
SEED_COPY=unmounted
setup_mark seed-copy
if [ -d "$SEED" ]; then seed_target /gate-target/target; fi

# THE ORDER, MEASURED (646c0ade). One line of JSON for the receipt: the
# newest seeded artifact's mtime, the oldest cloned source's (.git is
# not a source), the margin in seconds, and `order` — `clone-newer`
# (margin > 0), `SEED-NEWER` (a tie counts: cargo reads an artifact no
# older than its source as fresh), or `cold` (nothing was seeded, so
# nothing can be trusted wrongly). Worst pair against worst pair, so a
# positive margin covers every artifact against every source. awk keeps
# find's own text for the winner: its default print format would round
# an epoch to six digits.
seed_order_json() { # <target dir> <repo dir>
    local newest oldest
    newest=$(find "$1" -type f -printf '%T@\n' 2>/dev/null \
        | awk 'NR == 1 || $1 + 0 > m { m = $1 + 0; s = $1 } END { if (NR) print s }') || newest=""
    oldest=$(find "$2" -path "$2/.git" -prune -o -type f -printf '%T@\n' 2>/dev/null \
        | awk 'NR == 1 || $1 + 0 < m { m = $1 + 0; s = $1 } END { if (NR) print s }') || oldest=""
    python3 - "$newest" "$oldest" <<'PY'
import datetime, json, sys
newest, oldest = sys.argv[1], sys.argv[2]
def iso(t):
    if not t:
        return None
    return datetime.datetime.fromtimestamp(float(t), datetime.timezone.utc).isoformat(timespec="milliseconds")
out = {"seed_newest_artifact": iso(newest), "clone_oldest_source": iso(oldest)}
if newest and oldest:
    margin = float(oldest) - float(newest)
    out["margin_s"] = round(margin, 3)
    out["order"] = "clone-newer" if margin > 0 else "SEED-NEWER"
else:
    out["margin_s"] = None
    out["order"] = "cold" if not newest else "no-sources"
print(json.dumps(out, separators=(",", ":")))
PY
}

# Forge auth. The repo is not anonymously clonable: a bare clone dies
# with "could not read Username for http://...", which is the error
# dev-node-checkout.md called the last blocker. The token arrives as a
# FILE (secret forge-read, key token, mounted at /etc/forge) and is
# read by a credential helper rather than interpolated into the URL —
# argv is world-readable to anything sharing the pid namespace, and a
# token in the clone URL also lands in .git/config on the disk.
if [ -r /etc/forge/token ]; then
    git config --global credential.helper \
        '!f() { echo username=x-access-token; echo "password=$(cat /etc/forge/token)"; }; f'
else
    echo "gate-runner: /etc/forge/token missing - the clone will fail" >&2
fi

setup_mark tree
# --- the gate's tree (begin) ---
# Own clone: no dependency on the dev pod's PVC, so this Job schedules
# wherever its nodeSelector says — deliberately NOT the etcd node.
#
# ONE FETCH, NOT A CLONE AND A FETCH (backlog a531f508). This was
# `git clone --depth 50` of main and then `git fetch` of the branch:
# two connections to the forge and two transfers on every gate (about
# 122 a day), the second asking where the branch is after the
# bootstrap had already resolved it. Measured from the dev pod against
# the forge on 2026-10-18, five rounds each, checkout excluded: the
# clone and the fetch took 2.09-2.16 s and started git-remote-http 4
# times, the one fetch 1.77-1.87 s and 2. The repository is made empty
# and the one fetch brings both things the run reads: main (the trunk
# `gate.sh --auto` derives a car's scope from, and the seed decision
# compares against) and the commit being gated. `-t main` gives origin
# the single-branch refspec the clone wrote, so a later `git fetch
# origin` still means main.
t_tree=$SECONDS
git init -q /gate-target/repo
cd /gate-target/repo
git remote add -t main origin "$FORGE_URL"
# --- gated sha (begin) ---
# ONE SHA FOR THE SCRIPT AND THE TREE (design 1d7a1669). bootstrap.sh
# resolved the branch once and fetched THIS script from that commit, so
# the gate fetches and checks out that commit, not whatever the branch
# says now: a push in between would otherwise gate one tree with
# another tree's runner. A sha the forge no longer has (a force-push)
# fails the fetch and ends the run lost, by name - never a different
# tree. Started without the bootstrap (no GATE_SHA), the branch head as
# before, resolved once, here. The explicit refspec is still why
# origin/<branch> exists at all: a bare `git fetch origin <branch>`
# writes only FETCH_HEAD, and the checkout died on "origin/<branch> is
# not a commit" - the second reason this rig never completed a run.
if [ -n "$GATE_SHA" ]; then
    GATE_WANT="$GATE_SHA"
else
    GATE_WANT="+refs/heads/$GATE_BRANCH:refs/remotes/origin/$GATE_BRANCH"
fi
GATE_FETCH_STATUS=0
GATE_FETCH_OUTPUT=$(LC_ALL=C git fetch --depth 50 origin "+refs/heads/main:refs/remotes/origin/main" "$GATE_WANT" 2>&1) \
    || GATE_FETCH_STATUS=$?
if [ -n "$GATE_FETCH_OUTPUT" ]; then
    printf '%s\n' "$GATE_FETCH_OUTPUT" >&2
fi
if [ "$GATE_FETCH_STATUS" -ne 0 ]; then
    # The source was never judged. Use Git's local HTTP transport diagnostic
    # for a refusal, and leave missing refs and ambiguous failures as lost.
    while IFS= read -r GATE_FETCH_LINE; do
        case "$GATE_FETCH_LINE" in
            "fatal: unable to access '"*"': "*) GATE_FETCH_CAUSE=${GATE_FETCH_LINE#*"': "} ;;
            *) continue ;;
        esac
        case "$GATE_FETCH_CAUSE" in
            "Failed to connect to "*|"Could not resolve host: "*|"Connection timed out"*|\
            "Operation timed out"*|"The requested URL returned error: 50"[234])
                GATE_FETCH_REFUSAL="gate fetch: forge transport unavailable ($GATE_FETCH_CAUSE)"
                GATE_FETCH_RECEIPT=$(early_receipt refused refused_because "$GATE_FETCH_REFUSAL")
                retain_runtime_raw
                settle_early refused "$GATE_FETCH_RECEIPT" "$GATE_FETCH_RECEIPT" || true
                exit 2
                ;;
        esac
    done <<< "$GATE_FETCH_OUTPUT"
    fail_lost "could not fetch main and ${GATE_SHA:-the head of $GATE_BRANCH} from the forge (a gated sha the forge no longer has, or a forge that did not answer)"
fi
FORGE_FETCHES=1
GATE_TREE=$(git rev-parse --verify "${GATE_SHA:-origin/$GATE_BRANCH}^{commit}") \
    || fail_lost "fetched $GATE_BRANCH but ${GATE_SHA:-origin/$GATE_BRANCH} is not a commit"
# THE MERGE BASE IS THE SCOPE. The fetch is shallow from both tips, so
# a branch with 50 commits of its own, or one cut from a main more than
# 50 behind, arrives with no commit in common with main - and
# `gate.sh --auto` then derives no scope and refuses the car as having
# changed nothing. The clone this replaced fetched the branch without a
# depth, which found the long branch's base and still lost the old
# one's. Here both get the full history, on a second fetch named in the
# log; a deepen that fails leaves the run as it was, and says so.
if ! git merge-base origin/main "$GATE_TREE" >/dev/null 2>&1; then
    echo "gate-runner: $GATE_TREE shares no commit with main within depth 50 - fetching the full history"
    if git fetch -q --unshallow origin "+refs/heads/main:refs/remotes/origin/main" "$GATE_TREE"; then
        FORGE_FETCHES=2
    else
        echo "gate-runner: WARN: could not deepen; a scoped gate will find no merge base with main" >&2
    fi
fi
git checkout -B "$GATE_BRANCH" "$GATE_TREE"
HEAD_SHA=$(git rev-parse HEAD)
# --- gated sha (end) ---
# The tree's cost rides the receipt as `clone` (the summary block):
# seconds from the empty directory to the checkout, and the forge
# fetches it took. The bootstrap's own fetch is a separate process and
# is not counted here; the seed decision's re-read of main is added as
# `seed_fetches` before the receipt (9f3a6107).
CLONE_JSON="{\"s\":$((SECONDS - t_tree)),\"fetches\":$FORGE_FETCHES}"
echo "gate-runner: tree $GATE_BRANCH@$HEAD_SHA in $((SECONDS - t_tree))s, $FORGE_FETCHES forge fetch(es)"
# --- the gate's tree (end) ---
# The checkout is the last write to the sources and nothing has built
# yet, so this is the order cargo will judge. It rides the receipt as
# `seed_order` (the summary block below); a failed measurement is an
# absent field, never a failed gate.
t_order=$SECONDS
setup_mark seed-order
SEED_ORDER=$(seed_order_json /gate-target/target /gate-target/repo) || SEED_ORDER=""
echo "gate-runner: seed order ${SEED_ORDER:-<unmeasured>} (measured in $((SECONDS - t_order))s)"

export CARGO_TARGET_DIR=/gate-target/target
# THE CRATE CACHE SURVIVES THE RUN, and it is a correctness fix before
# it is a speed one. CARGO_HOME was unset once, so it defaulted inside
# the container and died with the pod — meaning every gate re-downloaded
# every dependency from static.crates.io, and every gate was therefore
# betting its verdict on several hundred consecutive successful fetches
# over a link that is measurably not that reliable.
#
# That bet lost on 2026-08-27 05:51Z: `clippy` was recorded as FAILED on
# fix/a-dropped-lookup-does-not-red-a-train when the real log said
#   error: failed to download from `https://static.crates.io/.../crc32fast`
#   Caused by: [7] Could not connect to server
# Every other check on that branch passed. A green branch was called red
# by the network, which is the same class of fault as the kaniko DNS
# break that cancelled a six-car train — and it is the likeliest
# explanation for the unexplainable clippy/fixture reds in backlog
# 9c7ed804, none of which reproduced by hand.
#
# So CARGO_HOME lives on the seed volume, which outlives every pod.
# Concurrent gates share it SAFELY without our lock: cargo has locked
# its package cache against concurrent processes since forever — this
# is the same arrangement as N developer builds sharing one ~/.cargo.
# The registry cache is content-addressed by version + checksum, so a
# stale entry cannot produce a wrong build — only a faster one.
#
# BUN'S DOWNLOAD CACHE JOINS IT (backlog 4bbf875d, 2026-10-16), for
# the same reason. HOME is /gate-target (gate-runner.yaml), so bun's
# default cache ($HOME/.bun/install/cache) started empty on every gate
# and died with it. The silenced web warm-up below filled it at minute
# 0; with that gone (car ade746a1), a non-web --auto gate's first
# package download is svelte-check's install ~40 minutes in, and a
# registry blip there cost the whole gate. BUN_INSTALL_CACHE_DIR is the
# first thing bun 1.3 reads for its cache (fetchCacheDirectoryPath, ahead
# of bunfig, BUN_INSTALL, XDG_CACHE_HOME and HOME), and the pin asks bun
# itself — `bun pm cache` — rather than trusting the spelling.
# Concurrent gates share it without our lock, as they share CARGO_HOME:
# bun extracts each tarball, integrity-checked against the lockfile, into
# a uniquely named temp directory and renames it into place with
# renameat2(RENAME_NOREPLACE), swapping atomically (RENAME_EXCHANGE)
# when another install got there first; a cached manifest is a temp file
# renamed over. A package directory therefore appears whole or not at
# all (bun-v1.3.14 src/install/extract_tarball.zig moveToCacheDirectory,
# src/sys/sys.zig renameatConcurrently — "gracefully handle duplicate
# concurrent `bun install` calls").
#
# BUN COPIES OUT OF IT; IT DOES NOT HARDLINK. bun's default backend is
# a hardlink, but /gate-seed and /gate-target are two separate subPath
# bind mounts of the gate disk (gate-runner.yaml, the gate container's
# volumeMounts), and link(2) answers EXDEV across mount points even on
# one filesystem — so bun falls back to a copy and every node_modules
# file is the gate's own inode (measured by review 2f67531c, and again
# by run 797f3b9b on bun 1.3.14: with cache and project on different
# mounts 0 of 14,697 node_modules files share an inode with the cache;
# on one mount all 14,697 do). That is what keeps a branch that
# rewrites a node_modules file in place from rewriting the shared cache
# under every later gate, train gates included. ONE mount for seed and
# workspace would turn the hardlinks, and that exposure, on: a change
# that merges them makes the gate's installs copy explicitly (bun
# install --backend=copyfile) in the same car.
#
# IT IS SWEPT, BECAUSE BUN LEAKS INTO IT. The container's /tmp is its
# overlay, a different device, so bun's temp-dir probe (a rename from
# /tmp into the cache) fails and it unpacks under <cache>/.tmp instead
# (PackageManagerDirectories.zig getTemporaryDirectory). Every install
# re-applies the root patchedDependencies patch and swaps the result in
# with RENAME_EXCHANGE, which never deletes the copy it swaps out, and a
# killed extract leaves its temp directory too. Measured by review
# 2f67531c with this tree's lockfile: three .tmp entries per install,
# ~2.4 MB and ~620 inodes, reclaimed by nothing; the dev pod's
# one-week-old cache was 658M, 376M of it .tmp. In /gate-target that
# died with the run; on the seed it grows without bound. So each gate
# removes the .tmp entries whose CTIME is over 240 minutes old. ctime,
# not mtime: the rename that swaps a directory out stamps its ctime on
# every filesystem, while whether it stamps the mtime too depends on
# the filesystem — xfs (the gate volume) does, ext4 keeps the old one
# (review 40731bb5, N1) — and an -mmin sweep on ext4 would take a
# directory another install may still be copying out of. 240 minutes
# is a full hour past the Job's activeDeadlineSeconds (10800 s) and the
# grace its pod gets to die, so no live install can own an entry that
# old, and the pin holds the hour. Only .tmp's ENTRIES (-mindepth 1):
# .tmp itself is as old as the cache. The count is of what rm REMOVED,
# and rm's errors stay on stderr (review 40731bb5, N2: it counted
# find's matches with the errors discarded, so a refused entry read as
# swept). Neither is ever fatal — two gates sweeping at once race for
# the same entries, and may each count one the other removed, and a
# sweep is never worth a gate. Measured 2026-10-16 (run 797f3b9b, bun 1.3.14,
# cache and project on different devices): six installs with no sweep
# left 18 entries and 15M, growing by 3 each; eight installs each behind
# this block, its age scaled to 30 s, held .tmp at 6. Its cost, on a
# copy of the dev pod's whole week of leaks (424 entries, 87k inodes,
# 337M): 0.004 s to find nothing old, 3.9 s to remove all of it — and a
# gate removes only what installs left since the previous gate's
# cutoff, so the gate's start pays a fraction of that. The rest of the
# cache is not trimmed, as cargo/ is not: it keeps every package
# version any gated branch's lockfile has named, including branches
# that never land.
#
# The [ -d ] probe is a SKEW guard: a session gating from a stale
# checkout renders the old manifest, which mounts no /gate-seed. That
# run must cost speed, not the gate — cold and loud beats dead.
#
# A CACHE ROOT IS A REAL DIRECTORY, OR IT IS REPLACED (backlog
# 822223ec, review 40731bb5 N5). Every gate runs branch code as the gate
# uid with /gate-seed writable, so a branch can leave a symlink or a
# file where a cache root should be. A live link sent every later gate's
# cache, and the .tmp sweep above, into the directory it named; a
# dangling one, or a file, killed every later gate at mkdir -p ("File
# exists") until a human removed it — both measured on a scratch seed.
# So each root, and the .tmp that bun unpacks into and the sweep reads,
# is checked before anything uses it, link first, since [ -d ] answers
# yes THROUGH a link: anything but a real directory is named on the log
# with its ctime (when it was planted, which places the gate that did
# it), removed — the link itself, never what it names — and a real
# directory made in its place.
# OWNERSHIP IS NOT CHECKED, deliberately: a branch runs as the gate uid
# without CAP_CHOWN, so all it can plant is owned by the gate uid, and
# an owner check cannot tell a planted root from a real one. The only
# root it would single out is one an older root-run gate made, and
# "recreating" that means deleting a cache other gates are reading.
# What this does NOT close is the rest of the writable-seed class, whose
# answer is a seed branch code cannot write, not a check at start: a
# branch gated BESIDE another can swap a root under it mid-run, and what
# is planted INSIDE a real root (a cached package, a file cargo reads
# from its home) is used as it stands.
# The `environment` phase: these caches and their sweep, the CPU bound,
# and the runtime evidence's start, up to the checks.
setup_mark environment
# --- download caches (begin) ---
if [ -d "$SEED" ]; then
    export CARGO_HOME="$SEED/cargo"
    export BUN_INSTALL_CACHE_DIR="$SEED/bun-install-cache"
else
    echo "gate-runner: /gate-seed is not mounted (manifest older than this script?) — running cold"
    export CARGO_HOME=/gate-target/cargo
    export BUN_INSTALL_CACHE_DIR=/gate-target/.bun/install/cache
fi
# EACH REFUSAL RIDES THE RECEIPT, not only this log (backlog cb78e618).
# The REFUSED line below died with the pod log, so a gate that replaced
# a planted root read exactly like one that found nothing, and the one
# fact that should reach a human — a branch planted something on the
# seed — reached nobody. SEED_REFUSALS keeps (path, what, ctime) per
# refusal as separate array words, so what a planted link names (the
# planting branch's own text) stays one field, and the receipt summary
# carries them as `seed_refusals`. Valid UTF-8 is retained; invalid bytes
# become replacement characters so Rust can read the JSON receipt.
# SEED_ROOTS_CHECKED is what makes an empty list mean "looked, all real" rather than "never
# looked": a runner that died before this point leaves no key at all.
# A root it CANNOT replace — a planted link under a seed directory the
# branch owned and chmodded 0555 — ends the run through fail_lost, whose
# early receipt carries the list and whose error names the root (review
# f545c047, F1: the ERR trap's receipt used to drop both, and said only
# a line number). The link's text is read past a sentinel, since a
# command substitution strips trailing newlines and the text is the
# planting branch's own (F2); the ctime is the UTC instant every other
# receipt time is, not stat's local text (F3).
SEED_REFUSALS=()
real_cache_dir() { # <path>: a real directory when it returns 0
    local what changed target
    if [ -L "$1" ]; then
        target=$(readlink -- "$1" || true; printf .)
        target=${target%.}
        target=${target%$'\n'}
        what="a symbolic link to '$target'"
    elif [ -e "$1" ] && [ ! -d "$1" ]; then
        what="a $(stat -c %F -- "$1" || true)"
    else
        mkdir -p -- "$1"
        return
    fi
    changed=$(date -u -d "@$(stat -c %Z -- "$1")" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null) || changed=""
    SEED_REFUSALS+=("$1" "$what" "$changed")
    echo "gate-runner: REFUSED $1: $what, not a real directory, changed $changed — gated branch code can plant one on the shared seed (backlog 822223ec); removing it and making a real one"
    rm -f -- "$1" && mkdir -p -- "$1" \
        || fail_lost "could not replace the planted seed root $1 ($what) — every gate on this seed dies here until it is removed (backlog cb78e618)"
}
real_cache_dir "$CARGO_HOME"
real_cache_dir "$BUN_INSTALL_CACHE_DIR"
real_cache_dir "$BUN_INSTALL_CACHE_DIR/.tmp"
SEED_ROOTS_CHECKED=yes
bun_tmp_swept=0
bun_tmp_stuck=0
while IFS= read -r -d '' entry; do
    if rm -rf -- "$entry"; then
        bun_tmp_swept=$((bun_tmp_swept + 1))
    else
        bun_tmp_stuck=$((bun_tmp_stuck + 1))
    fi
done < <(find "$BUN_INSTALL_CACHE_DIR/.tmp" -mindepth 1 -maxdepth 1 -cmin +240 -print0)
bun_tmp_note="swept $bun_tmp_swept stale .tmp entries"
if [ "$bun_tmp_stuck" -gt 0 ]; then
    bun_tmp_note="$bun_tmp_note, $bun_tmp_stuck could not be removed — rm's errors on stderr name them"
fi
echo "gate-runner: download caches CARGO_HOME=$CARGO_HOME BUN_INSTALL_CACHE_DIR=$BUN_INSTALL_CACHE_DIR ($bun_tmp_note)"
# --- download caches (end) ---

# WHAT THE CACHES HELD, ON THE RECEIPT (backlog e30098d3, finding 3 of
# review 2f67531c). The line above names the caches this gate uses and
# dies with the pod log when the Job is reaped; nothing durable said a
# gate ran on the seed's caches, or that they held anything. Nor can
# `web install`'s seconds stand in: measured 2026-10-19 over 52
# gate-runs of 2026-10-16, the install took 0-3 s on an empty per-run
# cache (runner 5185619e) and 0-1 s on the seed's (runner a5281011). So
# each cache is COUNTED here, before the checks, and again after them
# (CACHE_END, at `setup_mark checks-end`), and the receipt carries both
# as `caches`: crate archives under CARGO_HOME's registry/cache, and
# bun's `<name>@<version>@@@<n>` package directories, at the top or
# under a scope — not the per-name directories of symlinks bun keeps
# beside them, not .tmp. A count that cannot be read is `-`, which the
# receipt carries as null, never as a zero. Two finds of a few hundred
# directories each; no gate ever waits on this.
#
# WHAT IT DOES NOT PROVE: that what is cached is whole. bun 1.3.14
# renames an extracted package into place without an fsync first
# (sys.zig), so a node reset right after a cache miss could leave
# zero-length files at a final path that every later gate then copies
# from, since a hit is only "the directory exists" — and cargo's
# registry cache has the same residual in principle. Accepted, not
# fixed (e30098d3): no such reset-after-miss has been measured, a
# verify-on-hit would mean re-checking every package on every gate, and
# the repair is cheap and total — remove the seed's bun-install-cache
# (or cargo/) and the next gate refills it. The counts are what place
# such a fault: the first gate after the reset whose installs fail,
# beside a start count that did not grow.
# --- cache evidence (begin) ---
cache_counts() { # "<crate archives> <bun packages>", each `-` when unreadable
    local crates=- packages=-
    if [ -d "$CARGO_HOME/registry/cache" ]; then
        crates=$(find "$CARGO_HOME/registry/cache" -mindepth 2 -maxdepth 2 -name '*.crate' | wc -l) || crates=-
    elif [ -d "$CARGO_HOME" ]; then
        crates=0
    fi
    if [ -d "$BUN_INSTALL_CACHE_DIR" ]; then
        packages=$(find "$BUN_INSTALL_CACHE_DIR" -mindepth 1 -maxdepth 2 -path "$BUN_INSTALL_CACHE_DIR/.tmp" -prune \
            -o -type d -name '*@@@*' -print | wc -l) || packages=-
    fi
    echo "$crates $packages"
}
CACHE_START="$SEED $CARGO_HOME $BUN_INSTALL_CACHE_DIR $(cache_counts)"
read -r _ _ _ start_crates start_packages <<<"$CACHE_START"
echo "gate-runner: cache contents at start: $start_crates crate archive(s) in CARGO_HOME, $start_packages package(s) in BUN_INSTALL_CACHE_DIR"
# --- cache evidence (end) ---

# Build parallelism follows the CPU the container was actually GIVEN.
# It was pinned at 4, so raising the gate ceiling from 6 CPU to 20 in
# the build-node car bought nothing measurable: the gate was never
# bound at 20, it was bound at 4, and sixteen cores sat idle. A 20-CPU
# run on w-1 took 47 minutes against 40 on a 6-CPU control plane,
# which is what sent me looking.
#
# Read the CGROUP QUOTA, not nproc: inside a container nproc reports
# the node's core count (32 on w-1), not the slice the container may
# use, so it would oversubscribe by 60% here.
gate_cpus() {
    local q p
    if [ -r /sys/fs/cgroup/cpu.max ]; then
        read -r q p < /sys/fs/cgroup/cpu.max
        if [ "$q" != "max" ] && [ -n "$p" ] && [ "$p" -gt 0 ] 2>/dev/null; then
            echo $(( (q + p - 1) / p ))
            return
        fi
    fi
    nproc 2>/dev/null || echo 4
}
CPUS=$(gate_cpus)
[ "${CPUS:-0}" -ge 1 ] 2>/dev/null || CPUS=4

# RUST_TEST_THREADS stays at 2 ON PURPOSE. The suites share one
# postgres sidecar, and parallel DB-backed tests are what produced the
# /dev/shm exhaustion and the schema-load race this rig has already
# been bitten by. Raising both at once would also make the result
# unattributable. Widen it as a separate, measured change.
#
# What WAS widened is the number of test BINARIES at a time (backlog
# 2d234222): infra/cargo-test-wide.sh runs half of CARGO_BUILD_JOBS of
# them at once, at most four (the gate drive's bound, measured at eight
# by gate 62826a81) and no more than the sidecar's max_connections
# admits (62435ba1), each still 2 threads — its header says why, and the
# receipt's `test_binaries` says what it cost and, as `width_bound`,
# which bound set the width.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$CPUS}" RUST_TEST_THREADS="${RUST_TEST_THREADS:-2}"
export BOSS_GATE_RUNTIME_EVIDENCE=/gate-target/runtime-evidence.jsonl
export BOSS_GATE_SOURCE_HEAD="$HEAD_SHA"
python3 infra/gate-runner/runtime-evidence.py sample "$BOSS_GATE_RUNTIME_EVIDENCE" runner-start \
    || { echo 'gate-runtime-evidence: runner-start collection failed'; printf '%s\n' runner-start >> "${BOSS_GATE_RUNTIME_EVIDENCE}.failed"; }
# THE POSTGRES DATA VOLUME, READ BETWEEN CHECK BOUNDARIES (backlog
# 9cd74fd5). The manifest keeps the sidecar's data directory in memory
# with a sizeLimit and names its read-only mount in BOSS_GATE_PGDATA; the
# collector reads how full it is at every sample. A sample is a check
# boundary, the test check is ONE pair of them thirty minutes apart, and
# scratch databases are dropped again — so the boundaries alone can miss
# the peak the limit is judged by. This reads it every 15 s into the
# evidence's side journal and the receipt carries the peak
# (runtime_evidence.pgdata). It ends with this script, which is the
# container: nothing waits for it and nothing signals it. A manifest
# older than the volume sets no BOSS_GATE_PGDATA and starts nothing.
#
# IT IS NOT SILENCED (review bc011e92, F5; it was `> /dev/null 2>&1`, so
# a watcher that died read exactly like one never started). Its output is
# INHERITED here, and the collector moves its own stdout and stderr onto
# ${BOSS_GATE_RUNTIME_EVIDENCE}.watch as its first act: one line when it
# starts, one for its first failed reading, one if it dies - never a line
# per reading - and the receipt carries them as
# runtime_evidence.pgdata.watcher. What reaches THIS log is only what
# happens before that: python failing to start, or a branch whose
# collector predates `watch` saying "unknown runtime evidence action",
# once.
if [ -n "${BOSS_GATE_PGDATA:-}" ]; then
    python3 infra/gate-runner/runtime-evidence.py watch "$BOSS_GATE_RUNTIME_EVIDENCE" 15 &
fi
echo "gate-runner: building ${CARGO_BUILD_JOBS}-wide (cgroup quota), tests 2 threads per binary, binaries per infra/cargo-test-wide.sh"

# THIS IS A LOADED GATE, SAID TO THE WEB SUITES (backlog ebb750cd). On
# 2026-09-28 two trains went red in the web suite on tests that pass in
# well under a second on the dev pod — a mocked paint at 27.6 s against
# a 15 s expect, a unit file at 30.2 s against 30 s — while three gates
# each built cargo 20-wide on w-1's one NVMe. Their budgets are stated
# for a quiet run; under this, apps/web/src/dev-load.ts scales every one
# by its GATE_LOAD_SCALE. Only this runner sets it — a developer's run,
# wt-web and forge CI stay on the quiet budgets — and the name is pinned
# to the web tree's by the_gate_states_its_web_load.rs. No retry: what
# each test took goes on the receipt as `web_timings` (infra/gate.sh).
export BOSS_WEB_GATE_LOAD=1
echo "gate-runner: web budgets scaled for gate load (BOSS_WEB_GATE_LOAD=1; the factor is GATE_LOAD_SCALE in apps/web/src/dev-load.ts)"

# NO WEB WARM-UP HERE (backlog efd7f75c, 2026-10-15). This line used to
# install and build apps/web before the gate, `>/dev/null 2>&1 || true`,
# because on 2026-08-23 the mocked suite's webServer boot overran its
# timeout three times on a cold container. gate.sh then installed and
# built again, so every gate paid both twice, and the first pair left
# neither its time nor its failure anywhere: a reduction before storing
# (CLAUDE.md §Diagnosis). The reason is held where its comment said the
# durable fix would land: tests/run-mocked.ts owns readiness with a
# 240 s deadline (backlog 63a242ca), and the web suite's own build runs
# right before test:mocked. gate.sh's `web install` and `web-suite`
# checks do the install and the one build, each timed on the receipt;
# the_gate_builds_the_web_app_once.rs holds that.

RECEIPT=/gate-target/receipt.json
RECEIPTLESS_REFUSAL=
setup_mark checks
if BOSS_GATE_RECEIPT="$RECEIPT" ./infra/gate.sh ${GATE_MODE:-} > /gate-target/gate.log 2>&1; then
    VERDICT=green
elif [ "$?" -eq 2 ] && [ ! -s "$RECEIPT" ]; then
    # gate.sh reserves exit 2 for a refusal. Its startup checks can
    # decline before the receipt writer exists (backlog f98e0764).
    # Hold this receipt in memory: a full target may be what refused.
    VERDICT=refused
    diagnostic=$(tail -c 2048 /gate-target/gate.log || true)
    RECEIPTLESS_REFUSAL=$(early_receipt "$VERDICT" refused_because \
        "gate.sh exited 2 without a receipt${diagnostic:+: $diagnostic}")
else
    VERDICT=failed
fi
setup_mark checks-end
# The caches counted again, every check done (the "cache evidence"
# block says what the pair shows and what it does not).
CACHE_END=$(cache_counts)
python3 infra/gate-runner/runtime-evidence.py sample "$BOSS_GATE_RUNTIME_EVIDENCE" runner-finish \
    || { echo 'gate-runtime-evidence: runner-finish collection failed'; printf '%s\n' runner-finish >> "${BOSS_GATE_RUNTIME_EVIDENCE}.failed"; }
python3 infra/gate-runner/runtime-evidence.py merge "$BOSS_GATE_RUNTIME_EVIDENCE" "$RECEIPT" \
    || { echo 'gate-runtime-evidence: final receipt merge failed; original receipt preserved'; printf '%s\n' receipt-merge >> "${BOSS_GATE_RUNTIME_EVIDENCE}.failed"; }
# The whole of gate.log, before the extractor below reduces it (the
# gate-log retention block says why).
retain_gate_log /gate-target/gate.log "$RECEIPT"
retain_runtime_raw
# THE VERDICT COMES FROM THE RECEIPT, not from a second reading of the
# exit status (backlog c67bdbae). gate.sh already decided and wrote it
# down; deriving it again here made the fact live twice, and the two
# copies disagreed IN THE SAME WRITE — gate-run d14b0768 uploaded a
# receipt saying `refused` while reporting `failed` beside it, so a
# branch took a strike because the system of record was mid-roll and a
# live-reading lint declined to guess.
#
# AN INFRASTRUCTURE REFUSAL IS NOT A CONSIST FAILURE (CLAUDE.md
# §Diagnosis). gate.sh exits 2 for one and says in its own output that
# the run "judged nothing about the branch". The if above stays as the
# FALLBACK — an absent or malformed receipt leaves the invocation's
# verdict in place. Only a receiptless exit 2 supplies a refusal.
#
# Only the words the protocol's `verdict` enum declares are accepted
# here. A receipt naming anything else is ignored rather than reported:
# an unknown value would be refused by the field validator, and a
# refused report is a `lost` gate-run nobody can read.
if [ -s "$RECEIPT" ]; then
    from_receipt=$(jq -r '.verdict // empty' "$RECEIPT" 2>/dev/null || true)
    case "$from_receipt" in
        green|failed|lost|refused) VERDICT="$from_receipt" ;;
        *) : ;;
    esac
fi
trap - ERR

# --- failure detail (begin) ---
# WHAT FAILED, IN THE RECORD THAT OUTLIVES THE POD.
#
# The 2026-09-09 work made the receipt name the failing CHECK: 62 entries
# with a result and a duration each, which is what turned one diagnosis
# into a six-minute read. It stopped one level short. Gate-run 9dc722d2
# recorded verdict=failed with `test` correctly marked the single failure
# and nothing whatsoever about WHICH test - and the check name is not
# what a reader acts on. The failing test name was one grep away in this
# pod's log, and the pod log is REAPED: the receipt is the durable record
# (backlog 4a4d1227).
#
# So the sections this script already pulls out of gate.log for the
# stdout replay are also parsed for the part that has to survive - the
# failing test names, and the panic line with its file:line - and merged
# into the receipt as `fails` before it is reported.
#
# ONE PARSER. The replay and `fails` answer the same question ("what did
# the failed checks say"), so gate.log is read once and the replay text
# is written to a file the block below merely prints (CLAUDE.md §9a: a
# fact that would otherwise live twice). That also moves the old
# `|| tail -200` shell fallback INSIDE the parser, where it can say why
# it fired instead of firing silently.
#
# `fails` IS ALWAYS PRESENT, `[]` when nothing failed. The field was
# absent from every receipt gate.sh writes - so a reader saw `null`,
# while the pre-2026-09-09 four-field digests sitting beside it on older
# packets carried `[]`. "Nothing failed" and "nobody wrote the field"
# must not look the same.
#
# `fails_excerpt` IS THE REPLAY, ON THE RECORD (backlog 5708cbd5). Train
# #361's red gate (2026-09-14) took this one level further down: `fails`
# named the test and said "no panic line for it in this check's output",
# and the assertion text was in the replay below - which only `kubectl
# logs` serves, and the forge, the yard and `boss orient` cannot run it.
# So the SAME lines the replay prints for each failed check are written
# to the receipt as `fails_excerpt: {"<check>": "..."}`, bounded, so the
# gate-run packet's record-verdict step carries WHY and the red-train
# alert can attach it the way it attaches a forge check's log. It is
# `{}` when nothing failed, for the reason `fails` is `[]`.
#
# EVERY CAP BELOW IS DELIBERATE AND STATES ITSELF. A suite failing 200
# tests must not write a receipt nobody can read; a cap that silently
# drops the remainder is the 778 KB-log-tailed-to-16 KB defect wearing a
# different hat, so each one carries the count of what it left out. The
# excerpt's own caps are sized to the transport: the receipt rides the
# step's metadata as one JSON string, and `report_once` hands it to
# python as ONE argv string - 128 KB per argument on Linux - so ~24 KB of
# excerpt in all keeps the whole receipt well inside that with the rest
# of gate.sh's account beside it.
python3 - "$RECEIPT" /gate-target/gate.log /gate-target/failed-checks.txt <<'PY' || echo "gate-runner: failure-detail extractor crashed - the receipt keeps whatever gate.sh wrote"
import json, os, re, sys
from collections import deque

receipt_path, log_path, replay_path = sys.argv[1], sys.argv[2], sys.argv[3]

REPLAY_TAIL = 300      # lines per failed check replayed to the pod log
# Lines per failed check this parser reads. It was 2 000 while cargo
# stopped at the first failing binary, which put every failure at the
# end of the check. Since `--no-fail-fast` (backlog 3bef4198) an early
# binary's failure is followed by every later binary passing - tens of
# thousands of lines on a full gate - so the whole check is read; this
# bound only stops a runaway log from taking the pod's memory.
PARSE_TAIL = 400000
REPLAY_BLOCKS = 600    # lines of earlier failure blocks replayed ahead of the tail
RAW_TAIL = 200         # lines of gate.log when nothing can be parsed
PER_CHECK = 5          # named failures per check on the receipt
TOTAL_ENTRIES = 40     # entries on the whole receipt
ENTRY_CHARS = 400      # characters per entry
MESSAGE_LINES = 12     # lines of one panic message kept, before the entry's own clip
QUOTE_LINES = 3        # raw lines quoted for a check this cannot parse
EXCERPT_CHARS = 6000   # characters of `fails_excerpt` per failed check
EXCERPT_TOTAL = 24000  # characters of `fails_excerpt` on the whole receipt
EXCERPT_FLOOR = 400    # below this much budget left, a check's excerpt is omitted, stated
EXCERPT_CONTEXT = 40   # lines kept above the first failure marker

try:
    with open(log_path, errors="replace") as fh:
        LOG = [line.rstrip("\n") for line in fh]
except OSError:
    LOG = []


def raw_tail():
    """gate.log's own last words, for the cases nothing can be parsed."""
    if not LOG:
        return ["(gate.log is missing or empty - there is nothing to fall back to)"]
    return ["last %d of %d line(s) of gate.log:" % (min(RAW_TAIL, len(LOG)), len(LOG))] \
        + LOG[-RAW_TAIL:]


def sections(names):
    """The ::group:: block each named check wrote.

    gate.sh brackets every check with `::group::gate: <name>` /
    `::endgroup::`, so the failed sections can be lifted exactly and
    nothing else - a full gate.log is mostly successful build chatter.
    Returns name -> (last PARSE_TAIL lines, TRUE line count), because a
    reduction that cannot say what it dropped is the defect this whole
    block is about. An UNTERMINATED group is kept: that is a timeout, an
    OOM kill, a node reset mid-gate - one of the cases most worth
    explaining.
    """
    wanted = {"::group::gate: %s" % n: n for n in names}
    out, cur, buf, seen = {}, None, None, 0
    for line in LOG:
        if cur is None:
            name = wanted.get(line)
            if name is not None:
                cur, buf, seen = name, deque(maxlen=PARSE_TAIL), 0
        elif line == "::endgroup::":
            out[cur] = (list(buf), seen)
            cur, buf = None, None
        else:
            buf.append(line)
            seen += 1
    if cur is not None:
        out[cur] = (list(buf), seen)
    return out


RE_FAILED = re.compile(r"^test (\S+) \.\.\. FAILED")
RE_STDOUT = re.compile(r"^---- (\S+) stdout ----")
RE_LISTED = re.compile(r"^ {4}(\S+)$")
# `(<tid>)` between the thread's name and `panicked` is optional: rustc
# began printing the thread id there, and the pattern that did not allow
# it made gate-run a1664c7e report "no panic line for it in this check's
# output" over a panic sitting in the same receipt's `fails_excerpt`
# (backlog 2dc742c1, 2026-09-22). Both formats carry it.
RE_PANIC_OLD = re.compile(r"^thread '([^']*)'(?: \(\d+\))? panicked at '(.*)', (\S+)$")
RE_PANIC_NEW = re.compile(r"^thread '([^']*)'(?: \(\d+\))? panicked at (\S+):$")
# Where a panic's message stops: cargo's hint, a captured backtrace, or
# the `failures:` roll-call that follows the last block.
RE_MESSAGE_END = re.compile(r"^(note: run with `RUST_BACKTRACE|stack backtrace:$|failures:$)")
# No `\b` before `[: ]`: that class is already a non-word character, so
# the boundary only ever refused something - the coded `error[E0308]:`,
# whose `]` and `:` are both non-word, so `\b` could not sit between
# them. Every coded rustc error was dropped, and red train 1042cc8a
# (2026-10-19) quoted cargo's `could not compile` summary as its only
# error line while the E0308 and its file:line sat in the log tail
# (backlog 6e2709ab).
# svelte-check --output machine prefixes ERROR with an epoch timestamp.
# Keep this aligned with gate.sh's marker through the shared native fixture.
RE_ERROR = re.compile(r"^\s*(?:[0-9]+\s+)?(error(\[E\d{4}\])?|Error|ERROR)[: ]")
# Cargo's own summary of the errors above it. It names the crate, never
# the cause, so error_lines ranks it after every line that does.
RE_ERROR_SUMMARY = re.compile(r"^\s*error: (could not compile|aborting due to)\b")
RE_ARROW = re.compile(r"^\s*--> (\S+)")


def failing_tests(body):
    """Every test cargo said failed, in the order it said so.

    Three statements of the same fact, all real: the per-test
    `test X ... FAILED` line, the `---- X stdout ----` header above each
    panic, and the `failures:` list cargo prints at the end. The list is
    the only one certain to be within PARSE_TAIL of a long suite, so all
    three are read and deduped.
    """
    names, seen, in_list = [], set(), False

    def add(n):
        if n not in seen:
            seen.add(n)
            names.append(n)

    for line in body:
        if line.strip() == "failures:":
            in_list = True
            continue
        m = RE_FAILED.match(line) or RE_STDOUT.match(line)
        if m:
            add(m.group(1))
            in_list = False
            continue
        if in_list:
            m = RE_LISTED.match(line)
            if m:
                add(m.group(1))
            elif line.strip():
                in_list = False
    return names


def panics(body):
    """(test or None, location, message, thread) for each panic cargo
    printed.

    Attributed to the `---- <test> stdout ----` block it appeared in,
    falling back to the panicking thread's name - which for a plain
    `#[test]` IS the test name. Both cargo panic formats are read: the
    current two-line one (location, then the message) and the older
    single-line `panicked at 'msg', location`. The thread is kept
    because a block can hold more than one panic (see `own_panic`).
    """
    out, block = [], None
    for i, line in enumerate(body):
        m = RE_STDOUT.match(line)
        if m:
            block = m.group(1)
            continue
        m = RE_PANIC_OLD.match(line)
        if m:
            out.append((block or m.group(1) or None, m.group(3), m.group(2), m.group(1)))
            continue
        m = RE_PANIC_NEW.match(line)
        if m:
            out.append((block or m.group(1) or None, m.group(2), message_after(body, i),
                        m.group(1)))
    return out


THREAD_CHARS = 60      # characters of another thread's name quoted in an entry


def own_panic(test, found):
    """(location, message, the panics on other threads printed before it)
    for the panic that failed `test`, or None when its block has none.

    THE TEST THREAD'S PANIC, NOT THE FIRST ONE (backlog 33728b07). libtest
    runs each test on a thread named after it, and a task the test spawns
    panics into the same `---- <test> stdout ----` block. A test whose
    EXPECTED path panics in a spawned task prints that panic first: train
    gate-runs 73ec4f20 and 07c90481 (2026-11-04) named a deliberate
    `RecvError` on 'tokio-rt-worker' as the failure, and the assertion
    that failed sat on the test's own thread two lines below. Every
    reader of `fails` takes the first `panicked at` in an entry
    (failure_facts' classifier, the judged-red and drift readers), so the
    own thread's panic is chosen; with none on that thread (a harness
    that runs the test elsewhere) the first panic stands, as before."""
    mine = [(loc, msg, thread) for t, loc, msg, thread in found if t == test]
    if not mine:
        return None
    at = next((i for i, (_, _, thread) in enumerate(mine) if thread == test), 0)
    loc, msg, _ = mine[at]
    return loc, msg, [thread for _, _, thread in mine[:at]]


def message_after(body, i):
    """A current-format panic's message: EVERY line after the header up
    to cargo's own `note:` (or a backtrace, the next block, the roll-call),
    not the first one. Gate-run 2510ac65 (2026-09-24, backlog b53dca8c)
    recorded an assertion's header - "... and that relaunching is safe:"
    - and dropped the lines it introduced, which held the cause ("refused
    every connection for 0s"); only the excerpt had them. Bounded to
    MESSAGE_LINES, saying what it left; `clip` bounds the entry itself."""
    lines = []
    for nxt in body[i + 1:]:
        if RE_MESSAGE_END.match(nxt) or RE_STDOUT.match(nxt) \
                or RE_PANIC_OLD.match(nxt) or RE_PANIC_NEW.match(nxt):
            break
        if nxt.strip():
            lines.append(nxt.strip())
    if len(lines) > MESSAGE_LINES:
        lines = lines[:MESSAGE_LINES] + ["(+%d more message line(s); the excerpt has them)" % (
            len(lines) - MESSAGE_LINES)]
    return " ".join(lines)


# Playwright's own verdict lines, in the order a reader acts on them:
# the per-spec `✘` marker (the spec's name), the run's `N failed`
# roll-up, its `Error:` line, and the Expected/Received diff - whose
# `+`/`-` lines hold the received value (the 3 s click timeout the
# operator had to pull the Job log for).
RE_SPEC_FAIL = re.compile(r"^\s*✘\s")
RE_SPEC_SUMMARY = re.compile(r"^\s*\d+ failed\b")
RE_SPEC_DIFF_HEAD = re.compile(r"^\s*[-+] (Expected|Received)\b")
RE_SPEC_DIFF_LINE = re.compile(r"^\s*[-+] ")
RE_SPEC_DIFF_END = re.compile(r"^\s*>?\s*\d+ \||^\s*\d+\) ")   # the code frame, or the next failure
DIFF_LINES = 8         # `+`/`-` lines of one Expected/Received diff kept in its entry
DIFF_SCAN = 60         # lines read past a diff header before giving up on its end


def error_lines(body):
    """Error lines with their `-->` location, for checks that are not
    cargo-test-shaped: a compile error, clippy, svelte-check. This is as
    far as the evidence goes - no test name is invented from them.
    Cargo's `could not compile` / `aborting due to` summaries come last
    (stable, so each group keeps log order): with several crates failing
    they interleave with the causes, and PER_CHECK would otherwise quote
    summaries in place of a later crate's real error (backlog 6e2709ab)."""
    out = []
    for i, line in enumerate(body):
        if RE_ERROR.match(line):
            where = ""
            for nxt in body[i + 1:i + 3]:
                if RE_ERROR.match(nxt):
                    break
                m = RE_ARROW.match(nxt)
                if m:
                    where = " (%s)" % m.group(1)
                    break
            out.append((bool(RE_ERROR_SUMMARY.match(line)), line.strip() + where))
    # The same cause can be emitted by both lib and lib-test builds.
    # Keep distinct locations, but spend only one quoted slot per cause.
    return list(dict.fromkeys(e for _, e in sorted(out, key=lambda p: p[0])))


# A `✘` is printed for every test whose status is not `passed` - and
# that includes a `test.fail()` spec that failed exactly as told, which
# Playwright counts PASSED. The `✘` line alone cannot say which it was
# (the list reporter only colours the two differently, and the gate's
# log has no colour). Red gate-run 5b5a04d8 (2026-09-28, backlog
# 42981848) quoted four such specs as its first four verdict lines and
# cut one of the two that really timed out. Playwright's own roll-up
# CAN say: its `N failed` block lists exactly the tests whose outcome
# was unexpected, in the same `[project] › file:line:col › title` the
# `✘` line carries before its `(retry #n)` and `(duration)`. So a `✘` is
# quoted as a verdict when the roll-up counts its test failed, and the
# ones it does not are counted and said - never dropped in silence.
RE_SPEC_CROSS = re.compile(r"^\s*✘\s+(?:\d+\s+)?(.*)$")
RE_SPEC_LOCATION = re.compile(r"(\S+:\d+:\d+)")


def failed_by_rollup(body):
    """The test titles Playwright's `N failed` roll-up lists (each line
    indented under it), or `None` when the output holds no roll-up that
    names any - a run killed before Playwright's epilogue."""
    titles = []
    for i, line in enumerate(body):
        if not RE_SPEC_SUMMARY.match(line):
            continue
        indent = len(line) - len(line.lstrip())
        for nxt in body[i + 1:]:
            if not nxt.strip() or len(nxt) - len(nxt.lstrip()) <= indent:
                break
            titles.append(nxt.strip())
    return titles or None


def counted_failed(cross, titles):
    """Is this `✘` line's test one the roll-up counts failed?"""
    m = RE_SPEC_CROSS.match(cross)
    rest = m.group(1).strip() if m else cross.strip()
    return any(rest == t or rest.startswith(t + " (") for t in titles)


def unexpected_crosses(crosses, body):
    """(the `✘` lines to quote as verdicts, a note saying what the choice
    rests on - or None when every `✘` was a failure and the roll-up says
    so)."""
    if not crosses:
        return crosses, None
    titles = failed_by_rollup(body)
    if titles is None:
        return crosses, ("no Playwright roll-up naming the failed specs in this output (the "
                         "run ended before its summary), so an expected failure (test.fail) "
                         "cannot be told from a real one - every ✘ line is quoted")
    unmatched = [t for t in titles if not any(counted_failed(c, [t]) for c in crosses)]
    if unmatched:
        return crosses, ("Playwright's roll-up names %d failed spec(s) no ✘ line matches (first: "
                         "%s), so the ✘ lines cannot be sorted by it - every ✘ line is quoted"
                         % (len(unmatched), unmatched[0]))
    kept = [c for c in crosses if counted_failed(c, titles)]
    if len(kept) == len(crosses):
        return kept, None
    return kept, ("%d ✘ line(s) not quoted: Playwright's roll-up counts %d spec(s) failed and "
                  "these are not among them - an expected failure (test.fail, counted "
                  "passed) or a flaky spec's failed attempt (counted flaky)" % (
                      len(crosses) - len(kept), len(titles)))


# A TIMEOUT'S CAUSE, BESIDE ITS `✘` (backlog a766e20d). Red gate-run
# 5b5a04d8 (2026-09-28) failed on two specs, each `(4.0m)`, and the line
# that said why - `Test timeout of 240000ms exceeded while setting up
# "page".`, under each one's numbered `N) [project] › file:line:col ›
# title` block - matched no verdict pattern, so `fails` never quoted it,
# on the kind of red that made 8 same-head reds in 7 days. The same run
# quoted each block's `Error Context: test-results/…` line as an error:
# RE_ERROR takes `Error` and a space, and that line is the PATH of the
# page snapshot gate.sh keeps (see `context`), not a verdict. Only the
# Playwright reading refuses it; cargo and svelte still need the space.
RE_SPEC_NUMBERED = re.compile(r"^\s*\d+\) (\S.*?)[\s─]*$")
RE_SPEC_REASON = re.compile(r"^\s*(Test timeout of \d+ms exceeded\b.*?)\s*$")
RE_SPEC_CONTEXT_PATH = re.compile(r"^\s*Error Context: ")


def spec_reasons(body):
    """{numbered block's title: the timeout line under it}, first one
    per title (a retried test prints the same reason per attempt)."""
    out, title = {}, None
    for line in body:
        m = RE_SPEC_NUMBERED.match(line)
        if m:
            title = m.group(1)
            continue
        m = RE_SPEC_REASON.match(line)
        if m and title is not None:
            out.setdefault(title, m.group(1))
    return out


def with_reason(cross, reasons):
    """The `✘` line, and the reason its numbered block gives, if any."""
    for title, why in reasons.items():
        if counted_failed(cross, [title]):
            return "%s - %s" % (cross, why)
    return cross


def spec_verdicts(body):
    """Playwright's verdict lines, ranked - or `[]` for a check that is
    not Playwright-shaped (no `✘` marker and no `N failed` roll-up), so
    an `Error:` line from svelte-check is never called a failing spec -
    and a note, or None, saying which `✘` lines were set aside and why
    (see `unexpected_crosses`).
    Each Expected/Received diff is ONE entry: its two headers and up to
    DIFF_LINES of its `+`/`-` lines, saying how many more there were.
    (Backlog 3a6f61d6, 2026-09-18: until this ranking existed the alert
    quoted five of the mocked runner's connect-noise lines over the
    verdict beside them; the noise itself was deleted at its source on
    2026-09-19, 82b87a09, so nothing here filters it any more.)"""
    fails, summary, errors, diffs = [], [], [], []
    i = 0
    while i < len(body):
        line = body[i]
        if RE_SPEC_FAIL.match(line):
            fails.append(line.strip())
        elif RE_SPEC_SUMMARY.match(line):
            summary.append(line.strip())
        elif RE_SPEC_DIFF_HEAD.match(line):
            head, rows, scanned = [], [], 0
            while i < len(body) and RE_SPEC_DIFF_HEAD.match(body[i]):
                head.append(body[i].strip())
                i += 1
            # The diff's rows sit among unmarked context lines (`Array [`,
            # `]`) and end at the code frame or the next numbered failure.
            while i < len(body) and scanned < DIFF_SCAN \
                    and not RE_SPEC_DIFF_END.match(body[i]) \
                    and not RE_SPEC_FAIL.match(body[i]) \
                    and not RE_SPEC_SUMMARY.match(body[i]):
                if RE_SPEC_DIFF_LINE.match(body[i]):
                    rows.append(body[i].strip())
                i += 1
                scanned += 1
            kept = rows[:DIFF_LINES]
            if len(rows) > DIFF_LINES:
                kept.append("(+%d more diff line(s); the excerpt has them)" % (
                    len(rows) - DIFF_LINES))
            diffs.append(" / ".join(head + kept))
            continue
        elif RE_SPEC_CONTEXT_PATH.match(line):
            pass
        elif RE_ERROR.match(line) and line.lstrip().startswith("Error"):
            errors.append(line.strip())
        i += 1
    if not fails and not summary:
        return [], None
    fails, note = unexpected_crosses(fails, body)
    reasons = spec_reasons(body)
    fails = [with_reason(c, reasons) for c in fails]
    return fails + summary + errors + diffs, note


# bun's unit-test verdicts (backlog 4d928d0a). The 00:01Z train of
# 2026-09-28 was disassembled on web-suite and `fails` said only
# `error: script "test:unit" exited with code 1`, while the excerpt
# beside it named the file and the test that timed out. The web unit
# suites run one file per `bun test` process
# (apps/web/scripts/each-test-file-alone.ts), which prints a failing
# file's whole output under `===== <file> — exit N, run alone =====`.
# bun 1.3 prints an assertion's or a throw's `error:` line (and its `at`
# location) ABOVE the `(fail) <test> [ms]` line, and a timeout's reason
# (`^ this test timed out after …`) BELOW it.
RE_BUN_ALONE = re.compile(r"^===== (\S+) — exit (\d+), run alone =====$")
RE_BUN_FILE = re.compile(r"^(\S+[._](?:test|spec)\.[cm]?[jt]sx?):$")
RE_BUN_OUTCOME = re.compile(r"^\((pass|fail|skip|todo)\) (.*)$")
RE_BUN_FAIL = re.compile(r"^\(fail\) ")
RE_BUN_ERROR = re.compile(r"^(error: .+|[A-Z]\w*(?:Error|Exception)\b.*)$")
RE_BUN_AT = re.compile(r"^\s+at .*?\(?(\S+:\d+:\d+)\)?$")
RE_BUN_FRAME = re.compile(r"^\s*\d+ \|")
RE_BUN_REASON = re.compile(r"^\s+\^ (this test .+)$")


def bun_reason(body, since, i):
    """Why the `(fail)` at `i` failed: the timeout line below it, or the
    first error line bun printed since the previous outcome (with the
    lines that continue it, up to its `at` location, and the location)."""
    if i + 1 < len(body):
        m = RE_BUN_REASON.match(body[i + 1])
        if m:
            return m.group(1)
    return bun_error(body[since:i]) or "no error line above it in this check's output"


def bun_error(lines):
    """The first error bun printed in `lines`: its line, the non-blank
    lines continuing it up to its `at` location (MESSAGE_LINES at most,
    saying what it left), and that location."""
    start = next((k for k, l in enumerate(lines) if RE_BUN_ERROR.match(l)), None)
    if start is None:
        return ""
    msg, where = [lines[start].strip()], ""
    for nxt in lines[start + 1:]:
        m = RE_BUN_AT.match(nxt)
        if m:
            where = " (at %s)" % m.group(1)
            break
        if RE_BUN_FRAME.match(nxt) or RE_BUN_OUTCOME.match(nxt) or nxt.startswith("-----"):
            break
        if nxt.strip():
            msg.append(nxt.strip())
    if len(msg) > MESSAGE_LINES:
        msg = msg[:MESSAGE_LINES] + ["(+%d more message line(s); the excerpt has them)" % (
            len(msg) - MESSAGE_LINES)]
    return " ".join(msg) + where


def bun_failures(body):
    """(file, test or None, why) for each unit test bun said failed, in
    order - and for each file the per-file runner said failed with NO
    `(fail)` line (an import that threw, an unhandled error between
    tests), one entry naming the file and its first error."""
    out, file_, since = [], None, 0
    alone = []      # (file, exit code, header index)
    failed_in = set()
    for i, line in enumerate(body):
        m = RE_BUN_ALONE.match(line)
        if m:
            file_, since = m.group(1), i + 1
            alone.append((file_, m.group(2), i))
            continue
        m = RE_BUN_FILE.match(line)
        if m:
            if file_ is None or not file_.endswith(m.group(1)):
                file_ = m.group(1)
            since = i + 1
            continue
        m = RE_BUN_OUTCOME.match(line)
        if m:
            if m.group(1) == "fail":
                out.append((file_, m.group(2), bun_reason(body, since, i)))
                failed_in.add(file_)
            since = i + 1
    for n, (name, code, at) in enumerate(alone):
        if name in failed_in:
            continue
        end = alone[n + 1][2] if n + 1 < len(alone) else len(body)
        why = bun_error(body[at + 1:end]) or "no error line in its output"
        out.append((name, None, "exit %s, run alone, with no (fail) line: %s" % (code, why)))
    return out


RE_UNREACHABLE = re.compile(
    r"Unable to connect|Could not resolve host|Temporary failure in name resolution|"
    r"failed to lookup address|Connection timed out|Network is unreachable|"
    r"ConnectionRefused|ECONNREFUSED|ETIMEDOUT|EAI_AGAIN|"
    r"Couldn't connect to server|Could not connect to|error sending request for url")
# Two ways to say "I could not judge the tree" that must NOT be
# mistaken for "the tree is bad". A local backend refused (127.0.0.1,
# localhost) is the CAR's failure — a mocked suite reaching for a
# service it was never given — and stays a red (478347ad, corrected
# 2026-09-11 after exactly that misreading).
RE_LOCAL = re.compile(r"127\.0\.0\.1|localhost|\[::1\]")


def network_refusal(name, body):
    """`None`, or the reason a failed check is a REFUSAL rather than a
    verdict: its failure lines are connect/resolve errors against
    somewhere off this machine, and NOTHING judged the tree — no failing
    test, no panic, no compile error line that is not itself about the
    network. Gate-run 7522c115 (2026-09-11): 232 bun "Unable to connect"
    lines against registry.npmjs.org, verdict=failed against a branch
    that was never judged; the registry answered two minutes later.
    The receipt's own `fails` said "no cargo test failure" over the
    connect errors — the diagnosis was on the record and nothing acted.
    """
    hits = [l for l in body if RE_UNREACHABLE.search(l) and not RE_LOCAL.search(l)]
    if len(hits) < 3:
        return None
    if failing_tests(body) or panics(body) or spec_verdicts(body)[0] or bun_failures(body):
        return None
    judged = [e for e in error_lines(body) if not RE_UNREACHABLE.search(e)
              and not re.search(r"InstallFailed|install failed|network", e)]
    if judged:
        return None
    return ("network unreachable during %s: %d connect/resolve error line(s) and no test, "
            "panic or compile failure - the run could not judge the tree; re-gate when the "
            "network answers (first: %s)" % (name, len(hits), hits[0].strip()[:160]))


def clip(entry):
    """One entry, one line, bounded - and saying by how much."""
    entry = " ".join(entry.split())
    if len(entry) <= ENTRY_CHARS:
        return entry
    return entry[:ENTRY_CHARS] + "... (+%d char(s); the Job log replay has the full text)" % (
        len(entry) - ENTRY_CHARS)


RE_RESULT_LINE = re.compile(r"^test result: ")


def failure_blocks(body, before):
    """libtest's failure block for each binary that failed, among
    `body[:before]`: from its first `failures:` line through its
    `test result:` line, and the `error: test failed, to rerun pass
    `-p <crate> --test <binary>`` line after it, which names the binary.

    With `--no-fail-fast` (backlog 3bef4198) these are what a replay of
    the tail alone would lose: every later binary's passing output comes
    after them."""
    out, start = [], None
    for i, line in enumerate(body[:before]):
        if start is None and line.strip() == "failures:":
            start = i
        elif start is not None and RE_RESULT_LINE.match(line):
            end = i + 1
            while end < min(len(body), i + 3) and (not body[end].strip()
                                                   or body[end].startswith("error: test failed")):
                end += 1
            out.append((start, end))
            start = None
    return out


def selection(body, total):
    """What the replay prints for one check (and so what its excerpt is
    cut from): the last REPLAY_TAIL lines, preceded by every failure
    block that sits above them, bounded, with each omission stated.
    Returns (header, lines)."""
    tail_from = max(len(body) - REPLAY_TAIL, 0)
    tail = body[tail_from:]
    blocks = failure_blocks(body, tail_from)
    if not blocks:
        return "last %d of %d line(s):" % (len(tail), total), tail
    early = []
    for start, end in blocks:
        early += body[start:end]
    dropped = 0
    if len(early) > REPLAY_BLOCKS:
        dropped = len(early) - REPLAY_BLOCKS
        early = early[:REPLAY_BLOCKS]
    lines = early
    if dropped:
        lines.append("... (+%d line(s) of earlier failure blocks omitted - this replay keeps %d)"
                     % (dropped, REPLAY_BLOCKS))
    gap = tail_from - blocks[-1][1]
    lines.append("... (%d line(s) between the last failure block and the check's last %d "
                 "omitted - no failure block in them)" % (max(gap, 0), len(tail)))
    header = ("%d failure block(s) from earlier in the check, then its last %d of %d line(s):"
              % (len(blocks), len(tail), total))
    return header, lines + tail


RE_MARK = (RE_STDOUT, RE_PANIC_OLD, RE_PANIC_NEW, RE_ERROR, RE_SPEC_FAIL, RE_BUN_ALONE,
           RE_BUN_FAIL)


def marks_a_failure(line):
    """Does this line MARK a failure, for the excerpt's window?"""
    return any(r.match(line) for r in RE_MARK)


def excerpt(lines, budget):
    """One failed check's `fails_excerpt`: the replay's own lines,
    bounded to the smaller of EXCERPT_CHARS and what is left of
    EXCERPT_TOTAL - and saying what the bound removed.

    The selection is the replay's (`lines` IS what it prints), not a
    new one. The bound spends its budget where a reader acts: from
    EXCERPT_CONTEXT lines above the first line that MARKS the failure -
    a `---- <test> stdout ----` header, a panic, an error line - keeping
    the head from there, because cargo prints the panic first and the
    `failures:` roll-call last. With no marker the tail is kept: a check
    that said nothing this parser recognises is best explained by its
    last words.
    """
    cap = min(EXCERPT_CHARS, budget)
    text = "\n".join(lines)
    if len(text) <= cap:
        return text
    mark = next((i for i, l in enumerate(lines) if marks_a_failure(l)), None)
    budget_note = "this check's excerpt budget was %d char(s): %d per check, %d in all" % (
        cap, EXCERPT_CHARS, EXCERPT_TOTAL)
    if mark is None:
        kept = text[-cap:]
        return "... (%d char(s) before this omitted - %s; the Job log replay has them)\n%s" % (
            len(text) - cap, budget_note, kept)

    def from_line(start):
        note = ""
        if start:
            note = "... (%d line(s) before the first failure marker omitted; the Job log " \
                   "replay has them)\n" % start
        return note, "\n".join(lines[start:])

    note, text = from_line(max(mark - EXCERPT_CONTEXT, 0))
    if len(note) + len(text) <= cap:
        return note + text
    # TIGHT: the budget goes to the marker and the check's last words,
    # and the context above the marker is the first thing to go
    # (4077889a). For a web-suite red the marker is the per-spec `✘`
    # deep in Playwright's list, the 40 lines above it are passing
    # specs, and the `Error:`, the Expected/Received diff and the
    # `N failed` roll-up are at the END - a head-only cut from 40 lines
    # above held the chatter and lost the verdict. Cargo reads the same
    # way: the panic block at the marker, the `failures:` roll-call last.
    note, text = from_line(mark)
    if len(note) + len(text) <= cap:
        return note + text
    room = max(cap - len(note), 0)
    mid = "\n... (%%d char(s) omitted between the first failure marker and the check's last " \
          "words - %s; the Job log replay has the full text)\n" % budget_note
    share = room - len(mid % 0)
    if share < 2 * EXCERPT_FLOOR:
        return note + text[:room] + "\n... (+%d char(s) omitted - %s; the Job log replay " \
               "has the full text)" % (len(text) - room, budget_note)
    head = share // 2
    tail = share - head
    return note + text[:head] + mid % (len(text) - head - tail) + text[-tail:]


def panic_entry_shape(message):
    """A diagnostic prefix from the parsed panic message, before it is clipped."""
    message = message.strip().lower()
    if message.startswith("assertion "):
        return "assertion-prefix"
    if re.match(r"deadline (expired|exceeded|has elapsed|exhausted)\b", message):
        return "deadline-prefix"
    return "unknown"


def detail(name, got):
    """The text and diagnostic shape of each `fails` entry for one check.

    A precedence ladder, and every rung names which one it is standing
    on, so a reader never has to guess whether a line was parsed or
    merely quoted.
    """
    out = []

    def record(text, shape="unknown"):
        out.append((text, shape))

    if got is None:
        record("%s: no ::group:: block in gate.log - it failed before it ran, or gate.sh "
               "changed its grouping and this extractor needs updating" % name)
        return out
    body, total = got
    if not body:
        record("%s: the check produced no output at all" % name)
        return out

    tests = failing_tests(body)
    found = panics(body)

    if tests:
        for test in tests[:PER_CHECK]:
            own = own_panic(test, found)
            if own is None:
                record("%s: %s - FAILED, with no panic line for it in this check's "
                       "output" % (name, test), "unpanicked-rollup")
                continue
            loc, msg, before = own
            shape = panic_entry_shape(msg)
            if not before:
                record("%s: %s - panicked at %s: %s" % (name, test, loc, msg), shape)
                continue
            # The earlier panics are context, so they are counted and the
            # first one's thread named AHEAD of the located rung, where no
            # reader takes a location or a message from: their own
            # `panicked at` and message stay in the excerpt, whole, and a
            # second one here would read as a second located failure.
            # A thread's name is the spawner's free text, so one named
            # `panicked at x.rs:1:1: deadline exhausted` would put the
            # entry's FIRST delimiter inside this quote and every reader
            # would take its location and message from the name (review
            # 78a9d826 R1: failure_facts read the equipment phrase and
            # waived a branch's assertion as the drive's). The quote
            # spells the phrase `panicked-at`, before the cut so a cut
            # cannot leave a whole one; the excerpt prints the name as is.
            first = before[0].replace("panicked at", "panicked-at")
            if len(first) > THREAD_CHARS:
                first = first[:THREAD_CHARS] + "..."
            record("%s: %s - after %d panic(s) on other threads ('%s' first, quoted in the "
                   "excerpt), its own thread panicked at %s: %s" % (
                       name, test, len(before), first, loc, msg), shape)
        if len(tests) > PER_CHECK:
            record("%s: + %d more failing test(s) not named here (%d failed in all) - the "
                   "Job log replay lists them" % (name, len(tests) - PER_CHECK, len(tests)))
        return out

    unit = bun_failures(body)
    if unit:
        for file_, test, why in unit[:PER_CHECK]:
            if test is None:
                record("%s: %s - %s" % (name, file_, why))
            else:
                record("%s: %s - (fail) %s - %s" % (name, file_ or "(file not named)", test, why))
        if len(unit) > PER_CHECK:
            record("%s: + %d more failing unit test(s) not named here (%d in all) - the "
                   "excerpt and the Job log replay list them" % (
                       name, len(unit) - PER_CHECK, len(unit)))
        return out

    loose = [(loc, msg) for _, loc, msg, _ in found]
    if loose:
        for loc, msg in loose[:PER_CHECK]:
            record("%s: panicked at %s: %s (no failing test name in this check's "
                   "output)" % (name, loc, msg), panic_entry_shape(msg))
        if len(loose) > PER_CHECK:
            record("%s: + %d more panic(s) (%d in all)" % (
                name, len(loose) - PER_CHECK, len(loose)))
        return out

    specs, set_aside = spec_verdicts(body)
    if specs:
        record("%s: no cargo test failure in this check's output; %d playwright verdict "
               "line(s), first %d:" % (name, len(specs), min(PER_CHECK, len(specs))))
        if set_aside:
            record("%s: %s" % (name, set_aside))
        for spec in specs[:PER_CHECK]:
            record("%s: | %s" % (name, spec))
        if len(specs) > PER_CHECK:
            record("%s: + %d more verdict line(s) not quoted here - the excerpt has "
                   "them" % (name, len(specs) - PER_CHECK))
        return out

    errs = error_lines(body)
    if errs:
        record("%s: no cargo test failure in this check's output; %d error line(s), "
               "first %d:" % (name, len(errs), min(PER_CHECK, len(errs))))
        for error in errs[:PER_CHECK]:
            record("%s: | %s" % (name, error))
        return out

    said = [line for line in body if line.strip()]
    quoted = said[-QUOTE_LINES:]
    record("%s: nothing this parser recognises - no failing test, no panic, no error "
           "line; last %d of %d line(s) quoted verbatim:" % (name, len(quoted), total))
    for line in quoted:
        record("%s: | %s" % (name, line))
    return out


# WHAT PLAYWRIGHT SAW, ON THE RECORD (backlog 4d928d0a). gate.sh keeps
# every error context a failed web suite wrote - the page snapshot at the
# moment a spec failed - whole, in a file beside the receipt, and names
# it under `evidence`. That file dies with this pod, so it is copied onto
# the receipt as `fails_context: {"<check>": "..."}` and into the replay.
# Bounded like the excerpt, for the same transport, per spec so a
# mass-fail still shows more than one page, and every cut states itself.
CONTEXT_PER_SPEC = 2000   # characters of one spec's context on the receipt
CONTEXT_CHARS = 6000      # characters of `fails_context` per check
CONTEXT_TOTAL = 12000     # characters of `fails_context` on the whole receipt
CONTEXT_REPLAY = 20000    # lines of a check's kept evidence replayed to the pod log


def spec_contexts(text):
    """The kept file, split on the `===== <path> =====` header gate.sh
    writes above each spec's context."""
    blocks = []
    for line in text.split("\n"):
        if (line.startswith("===== ") and line.endswith(" =====")) or not blocks:
            blocks.append([line])
        else:
            blocks[-1].append(line)
    return ["\n".join(b).rstrip("\n") for b in blocks if any(l.strip() for l in b)]


RE_CONTEXT_LOCATION = re.compile(r"^- Location: (\S+)$", re.M)


def context(text, budget, failed=None):
    """One check's `fails_context`: each spec's context up to
    CONTEXT_PER_SPEC, as many as fit the smaller of CONTEXT_CHARS and
    what is left of CONTEXT_TOTAL, then a line saying how many there
    were and what was left out.

    Playwright writes a context for an expected failure (`test.fail`)
    too, so the contexts of the specs its roll-up counts `failed` are
    placed first: gate-run 5b5a04d8 spent its budget on four expected
    failures and omitted `it-map-routes.mocked.spec.ts:163`'s page, one of
    the two that timed out (backlog 42981848). Nothing is dropped for
    it - the order changes, the count and the replay do not. Since
    a766e20d gate.sh keeps only the contexts its roll-up lists, so this
    order matters only when it could not read one."""
    specs = spec_contexts(text)
    at = {m.group(1) for t in (failed or []) for m in [RE_SPEC_LOCATION.search(t)] if m}
    first = [s for s in specs if any(m in at for m in RE_CONTEXT_LOCATION.findall(s))]
    specs = first + [s for s in specs if s not in first]
    cap = min(CONTEXT_CHARS, budget)
    out, used = [], 0
    for spec in specs:
        piece = spec
        if len(piece) > CONTEXT_PER_SPEC:
            piece = piece[:CONTEXT_PER_SPEC] + (
                "\n... (+%d char(s) of this context omitted - the receipt keeps %d per spec; "
                "the Job log replay has it whole)" % (len(spec) - CONTEXT_PER_SPEC,
                                                     CONTEXT_PER_SPEC))
        if used + len(piece) + 1 > cap - 400:
            break
        out.append(piece)
        used += len(piece) + 1
    note = "(%d spec context(s) in all" % len(specs)
    if first and len(first) < len(specs):
        note += ("; the %d of the spec(s) Playwright's roll-up counts failed come first, the "
                 "rest (an expected failure writes one too) after" % len(first))
    if len(out) < len(specs):
        note += ("; %d omitted here - the receipt keeps %d char(s) of them per check, %d in "
                 "all; the Job log replay has them whole" % (len(specs) - len(out), CONTEXT_CHARS,
                                                             CONTEXT_TOTAL))
    return "\n".join(out + [note + ")"])


def read_evidence(path):
    """(text, None) or (None, why it could not be read)."""
    try:
        with open(path, errors="replace") as fh:
            return fh.read(), None
    except (OSError, TypeError) as exc:
        return None, "(the evidence file %s could not be read: %s)" % (path, exc)


def write(entries, replay, excerpts=None, contexts=None):
    with open(replay_path, "w") as fh:
        fh.write("\n".join(replay) + ("\n" if replay else ""))
    if entries is None:
        return
    RECEIPT["fails_excerpt"] = excerpts or {}
    RECEIPT["fails_context"] = contexts or {}
    fails = [text for text, _ in entries]
    if len(entries) > TOTAL_ENTRIES:
        omitted = entries[TOTAL_ENTRIES - 1:]
        # Count only the detail rows removed here (e9e0e755). Per-check
        # summaries and unrecognised evidence remain unknown. The fixed
        # labels and counts fit the old entry cap and carry no clearance.
        counts = dict.fromkeys(("assertion-prefix", "deadline-prefix", "unpanicked-rollup",
                                "unknown"), 0)
        for _, shape in omitted:
            counts[shape] += 1
        shapes = ", ".join("%s=%d" % item for item in counts.items())
        dropped = len(omitted)
        fails[TOTAL_ENTRIES - 1:] = [
            "+ %d more entr%s omitted - this receipt caps `fails` at %d so it stays readable; "
            "the Job log replay has the rest (omitted entry shapes %s)" % (
                dropped, "y" if dropped == 1 else "ies", TOTAL_ENTRIES, shapes)]
    RECEIPT["fails"] = [clip(e) for e in fails]
    tmp = receipt_path + ".tmp"
    with open(tmp, "w") as fh:
        json.dump(RECEIPT, fh, indent=2)
    os.replace(tmp, receipt_path)


# An unreadable receipt is evidence too, and rewriting it would destroy
# the only copy. Hand over the log's last words and leave the file alone;
# the summary block below reports `verdict: unreadable` on its own.
try:
    with open(receipt_path) as fh:
        RECEIPT = json.load(fh)
    if not isinstance(RECEIPT, dict):
        raise ValueError("receipt is not an object")
except Exception as exc:
    write(None, ["gate-runner: receipt unreadable (%s); falling back to the raw tail" % exc]
          + raw_tail())
    raise SystemExit(0)

checks = RECEIPT.get("checks")
failed = [c.get("name") for c in checks if isinstance(c, dict) and c.get("result") != "pass"] \
    if isinstance(checks, list) else []
failed = [n for n in failed if isinstance(n, str)]

if not failed:
    if RECEIPT.get("verdict") == "green":
        write([], [])
        raise SystemExit(0)
    # A verdict with no failed check means the run ended OUTSIDE a check:
    # the headroom guard refusing, or a crash before the receipt. That is
    # not a consist failure and the record has to be able to say so.
    note = ("no check is marked failed - the run ended outside a check (a headroom refusal, "
            "or a crash before the receipt)")
    if RECEIPT.get("refused_because"):
        note += "; see `refused_because` on this receipt"
    write([(note, "unknown")], ["gate-runner: verdict is %s but %s" % (RECEIPT.get("verdict"), note)]
          + raw_tail())
    raise SystemExit(0)

found = sections(failed)
# A run whose EVERY failed check could not reach the network judged
# nothing: the receipt becomes a refusal in the shape gate.sh writes for
# its own disk floor (`verdict: refused`, `refused_because`), so the
# strike rule, the yard and `red_verdict_detail` read it as the
# infrastructure's failure, not the branch's. One judged failure among
# the failed checks keeps the red: a test that failed is a verdict.
refusals = []
for name in failed:
    got = found.get(name)
    why = network_refusal(name, got[0]) if got and got[0] else None
    if why is None:
        refusals = []
        break
    refusals.append(why)
if refusals:
    RECEIPT["verdict"] = "refused"
    RECEIPT["refused_because"] = "; ".join(refusals)
entries, replay, excerpts = [], [], {}
for name in failed:
    got = found.get(name)
    entries += detail(name, got)
    replay.append("")
    replay.append("----- FAILED: %s -----" % name)
    if got is None:
        replay.append("  (no ::group:: block for this check in gate.log - it failed before it")
        replay.append("   ran, or gate.sh changed its grouping and this extractor needs updating)")
        excerpts[name] = "(no ::group:: block for this check in gate.log)"
        continue
    body, total = got
    if not body:
        replay.append("  (the check produced no output at all)")
        excerpts[name] = "(the check produced no output at all)"
        continue
    header, tail = selection(body, total)
    replay.append("  " + header)
    replay += ["  " + line for line in tail]
    # The receipt's copy of the same lines, within what the total cap
    # has left. A check the total cannot fit still gets an entry that
    # says so: an absent key would read as "nothing to say".
    left = EXCERPT_TOTAL - sum(len(e) for e in excerpts.values())
    if left < EXCERPT_FLOOR:
        excerpts[name] = "(excerpt omitted - this receipt caps `fails_excerpt` at %d char(s) " \
                         "in all and %d check(s) before this one used it; the Job log replay " \
                         "has it)" % (EXCERPT_TOTAL, len(excerpts))
    else:
        excerpts[name] = excerpt(tail, left)

# The evidence gate.sh kept for a failed check, onto the record and into
# the replay - see "WHAT PLAYWRIGHT SAW" above.
contexts = {}
evidence = RECEIPT.get("evidence")
for name, path in (evidence.items() if isinstance(evidence, dict) else []):
    text, why = read_evidence(path)
    replay.append("")
    replay.append("----- EVIDENCE: %s (%s) -----" % (name, path))
    if text is None:
        contexts[name] = why
        replay.append("  " + why)
        continue
    lines = text.split("\n")
    kept = lines[:CONTEXT_REPLAY]
    replay += ["  " + line for line in kept]
    if len(lines) > CONTEXT_REPLAY:
        replay.append("  ... (+%d line(s) omitted - this replay keeps %d, and the file itself "
                      "died with this pod)" % (len(lines) - CONTEXT_REPLAY,
                                                                   CONTEXT_REPLAY))
    left = CONTEXT_TOTAL - sum(len(c) for c in contexts.values())
    got = found.get(name)
    failed_specs = failed_by_rollup(got[0]) if got and got[0] else None
    contexts[name] = context(text, left, failed_specs) if left >= EXCERPT_FLOOR else (
        "(context omitted - this receipt caps `fails_context` at %d char(s) in all; the Job "
        "log replay has it)" % CONTEXT_TOTAL)
write(entries, replay, excerpts, contexts)
PY
# --- failure detail (end) ---

# THE WORD FOLLOWS THE RECEIPT, AGAIN (review 7e5356f7, N1). The block
# above can REWRITE the receipt to a refusal - every failed check failed
# for want of the network - after VERDICT was taken from it, so the step
# said `failed` over a receipt saying `refused`: the two-sources shape
# c67bdbae was filed about, re-made one block later. `boss gate --wait`
# and auto-park read the word, the strike rule and the yard read the
# receipt. One reading: if the receipt now refuses, so does the word.
if [ -s "$RECEIPT" ] && [ "$(jq -r '.verdict // empty' "$RECEIPT" 2>/dev/null || true)" = refused ]; then
    VERDICT=refused
fi

# --- main, re-read for the seed (begin) ---
# THE SEED DECISION'S FETCH IS COUNTED (backlog 9f3a6107). The decision
# at the end asks the forge whether main moved during the gate, which is
# a deliberate second fetch of main; it used to make it inside
# `$(seed_decision)`, after this receipt was written, so `clone.fetches`
# read 1 on a run that had gone to the forge twice. It is made here
# instead, by the same rule the decision applied (a seed to refresh, a
# green verdict - the verdict is final above), and rides the receipt as
# `clone.seed_fetches`, beside the tree's own `fetches`: one is what the
# tree cost, the other what the seed check cost, and their sum is every
# trip the run made but one: a --unshallow deepen above that FAILS is not
# counted in `fetches` (review 1527ebca, N2; the tree's count is left as
# it is here). The decision then reads SEED_MAIN and fetches
# nothing. A failed fetch was still a trip, so it is counted too.
#
# BOUNDED, BECAUSE THE VERDICT IS NOT LEFT YET (review 1527ebca, B2).
# This runs before `leave_verdict`; inside seed_decision it ran after.
# Unbounded, a forge that accepts and never answers held a green gate's
# receipt line and termination message unwritten for as long as it
# stalled, and a container that ended meanwhile was settled `lost`. So
# the trip has 60 s (KILL 5 s later), and a fetch the bound stopped is
# a failed one: the seed is not refreshed, and the trip is counted.
# Pinned against a listener that accepts and never answers
# (a_stalled_forge_cannot_hold_the_verdict).
SEED_MAIN=not-needed
SEED_FETCHES=0
if [ -d "${SEED:-}" ] && [ "${VERDICT:-}" = green ]; then
    SEED_FETCHES=1
    if timeout -k 5 60 git fetch --depth 50 origin "+main:refs/remotes/origin/main" >/dev/null 2>&1; then
        SEED_MAIN=fetched
    else
        SEED_MAIN=fetch-failed
    fi
fi
[ -z "${CLONE_JSON:-}" ] || CLONE_JSON="${CLONE_JSON%\}},\"seed_fetches\":$SEED_FETCHES}"
# --- main, re-read for the seed (end) ---

# --- receipt summary (begin) ---
# THE PACKET KEEPS THE WHOLE RECEIPT.
#
# `infra/gate.sh` writes a rich account of the run — mode, scope, head,
# dirty, host, ci, free_gb, unverifiable[], every check with its result
# and its duration, and `refused_because` when it declined. Each of
# those fields exists because some reader once had to go and re-derive
# it, and its own comment says so.
#
# This block used to REDUCE that to {verdict, head, mode, fails} before
# reporting, and the rest died on /gate-target with gate.log when the
# Job was reaped. Measured on a live gate-run packet (86553d4f): the
# receipt the packet kept was 101 characters. So `boss-jobs`' yard,
# which reads `receipt.checks` to name a red gate's failing check, found
# nothing to read; `dirty`, which train.rs refuses to board on, never
# arrived; and "which check was slow" was unanswerable from the record.
#
# §Diagnosis: a verdict someone must go re-derive is not a verdict. The
# whole receipt costs a few hundred bytes on the packet, which is the
# cheapest evidence in this pipeline.
#
# COMPACT, one line: `gate-runner: receipt $SUMMARY` below is the third
# copy of the verdict — the one `kubectl logs` serves when the PVC and
# the packet do not (cf0021ae) — and a greppable line has to stay one
# line. `fails` is not re-derived here either — the block above already
# merged it into the receipt this reads, and it is NOT a copy of `checks`:
# `checks` says which check failed, `fails` says which TEST and where it
# panicked, which is the part `checks` cannot carry and a reader acts on.
# A `fails` that merely restated the check names would be a fact living
# twice inside one document with nothing holding the two equal
# (CLAUDE.md §9a), which is why it does not.
#
# `seed_order` is the runner's own measurement, not gate.sh's: whether
# every cloned source is newer than every seeded artifact (646c0ade). It
# is added to an unreadable receipt too — a run that died is exactly
# the one whose build a reader may want to rule a stale artifact out of.
#
# `runner_source` / `runner_sha256` (and `runner_fallback_reason` when
# there is one) name the script that produced this receipt — the
# "runner provenance" block at the top (backlog e3100bc8).
#
# `clone` is what the gate's tree cost: `s`, seconds from the empty
# directory to the checkout, and `fetches`, the forge fetches it took
# (the "the gate's tree" block; backlog a531f508), so the one-fetch
# claim is read off every receipt rather than believed; `seed_fetches`,
# the seed decision's re-read of main (0 or 1; backlog 9f3a6107).
#
# `timeline` is the "runner timeline" marks at the top (backlog
# d777b20a): `runner_started_at`, each phase's `at` and `s` (the next
# mark's instant less its own, so the checks' seconds end at
# `ended_at`), the seed copy's `outcome` and `seed_head`, and `setup_s`,
# runner start to the checks. Beside the packet's `queued_at` and
# `launched_at` it divides a gate's wall time into queue, pod start,
# setup and checks. An unread instant is null, and so is every number
# it would have entered; no marks at all is no key.
#
# `caches` is the "cache evidence" block (backlog e30098d3): the two
# cache paths, `on_seed` when both are under the seed, and each cache's
# count at the start and the end of the checks. An unread count is null;
# a runner that counted nothing adds no key.
#
# `seed_refusals` is the "download caches" block's SEED_REFUSALS
# (backlog cb78e618): one {path, found, changed_at} per seed cache root
# that was not a real directory and was replaced — `changed_at` is its
# ctime as a UTC instant, which places the gate that planted it. An empty
# list is a runner that checked every root and found each real; no key
# is a runner that never reached the check (a run that died after it
# carries the list on early_receipt's lost). The words come after the
# fixed arguments, three per refusal, so nothing a planted link names
# can split into a second entry.
SUMMARY=$(python3 - "$RECEIPT" "$HEAD_SHA" "${SEED_ORDER:-}" \
    "${RUNNER_SOURCE:-}" "${RUNNER_SHA256:-}" "${RUNNER_FALLBACK_REASON:-}" \
    "${CLONE_JSON:-}" "${SETUP_MARKS:-}" "${SEED_COPY:-}" \
    "${CACHE_START:-}" "${CACHE_END:-}" "${SEED_ROOTS_CHECKED:-}" \
    "${RECEIPTLESS_REFUSAL:-}" \
    ${SEED_REFUSALS[@]+"${SEED_REFUSALS[@]}"} <<'PY'
import datetime, json, sys
def instant(at):
    try:
        return datetime.datetime.strptime(at, "%Y-%m-%dT%H:%M:%S.%fZ")
    except ValueError:
        return None
def seconds(start, end):
    a, b = instant(start or ""), instant(end or "")
    return round((b - a).total_seconds(), 3) if a and b else None
def timeline():
    marks = [(m.split("=", 1) + [""])[:2] for m in sys.argv[8].split()]
    if not marks:
        return None
    ats = {name: (at if instant(at) else None) for name, at in marks}
    phases = []
    for i, (name, at) in enumerate(marks):
        if name == "checks-end":
            continue
        following = marks[i + 1][1] if i + 1 < len(marks) else ""
        phase = {"phase": name, "at": ats[name], "s": seconds(at, following)}
        if name == "seed-copy" and sys.argv[9]:
            outcome, _, head = sys.argv[9].partition(" ")
            phase["outcome"] = outcome
            if head:
                phase["seed_head"] = head
        phases.append(phase)
    return {"runner_started_at": ats.get("prepare"),
            "setup_s": seconds(ats.get("prepare"), ats.get("checks")),
            "ended_at": ats.get("checks-end"),
            "phases": phases,
            "method": "date -u at each phase boundary of infra/gate-runner/run.sh, to the "
                      "millisecond; a phase's s runs to the next mark"}
def caches():
    start, end = sys.argv[10].split(), sys.argv[11].split()
    if len(start) < 3:
        return None
    seed, cargo, bun = start[:3]
    def count(words, i):
        try:
            return int(words[i])
        except (IndexError, ValueError):
            return None
    under = seed.rstrip("/") + "/"
    return {"cargo_home": cargo, "bun_install_cache_dir": bun,
            "on_seed": cargo.startswith(under) and bun.startswith(under),
            "cargo_crates": {"start": count(start, 3), "end": count(end, 0)},
            "bun_packages": {"start": count(start, 4), "end": count(end, 1)},
            "method": "crate archives under CARGO_HOME/registry/cache and bun package "
                      "directories under BUN_INSTALL_CACHE_DIR, counted before and after the "
                      "checks; a start above zero began on a populated cache, an end equal to "
                      "it downloaded nothing into it (concurrent gates share the seed's), and "
                      "neither says the cached files are whole: no integrity is checked"}
def seed_refusals():
    if sys.argv[12] != "yes":
        return None
    words = [word.encode("utf-8", "surrogateescape").decode("utf-8", "replace")
             for word in sys.argv[14:]]
    return [{"path": words[i], "found": words[i + 1], "changed_at": words[i + 2] or None}
            for i in range(0, len(words) - 2, 3)]
def with_order(body):
    marked = timeline()
    if isinstance(body, dict) and marked:
        body["timeline"] = marked
    cached = caches()
    if isinstance(body, dict) and cached:
        body["caches"] = cached
    refused = seed_refusals()
    if isinstance(body, dict) and refused is not None:
        body["seed_refusals"] = refused
    if isinstance(body, dict) and sys.argv[3]:
        try:
            body["seed_order"] = json.loads(sys.argv[3])
        except ValueError:
            body["seed_order"] = {"unparsed": sys.argv[3]}
    if isinstance(body, dict) and sys.argv[7]:
        try:
            body["clone"] = json.loads(sys.argv[7])
        except ValueError:
            body["clone"] = {"unparsed": sys.argv[7]}
    if isinstance(body, dict) and sys.argv[4]:
        body["runner_source"] = sys.argv[4]
        body["runner_sha256"] = sys.argv[5] or None
        if sys.argv[6]:
            body["runner_fallback_reason"] = sys.argv[6]
    return body
try:
    print(json.dumps(with_order(json.load(open(sys.argv[1]))), separators=(",", ":")))
except Exception as e:
    # An observed receiptless exit 2 carries the refusal prepared above.
    # Other missing or unparseable receipts stay explicitly unreadable.
    body = (json.loads(sys.argv[13]) if sys.argv[13] else
            {"verdict": "unreadable", "head": sys.argv[2], "error": str(e)})
    print(json.dumps(with_order(body), separators=(",", ":")))
PY
)
# --- receipt summary (end) ---
# THE VERDICT GOES IN THE LOG BEFORE IT GOES ANYWHERE ELSE.
#
# It used to live in exactly two places, and on 2026-08-25 both were
# lost at once (cf0021ae): the gate passed 30/30 on
# chore/the-build-leaves-the-control-plane, w-1 rebooted before the
# pod finished, and the receipt survived only on the PVC — it had to
# be recovered by mounting the disk in a throwaway pod. The pod log
# is the third copy, it costs one line, and `kubectl logs` reaches
# it without mounting anything.
# --- verdict delivery (begin) ---
# THE RECEIPT LINE AND ITS TRAILER, in the log of every layout (the
# "verdict carrier" block above says what they are and who reads them),
# and - carried - nothing else: the conductor records this verdict on
# the packet, and this pod makes no request. A runner handed no carrier
# reports for itself, as it always did.
#
# `runtime_evidence` is stated on the carried receipt when the merge
# above left none - the default the report used to add on its way out,
# so "nobody collected it" and "nobody wrote the field" stay different.
# A receipt jq cannot read is left exactly as it is.
if carried; then
    SUMMARY=$(printf '%s' "$SUMMARY" | jq -c 'if type == "object" and (has("runtime_evidence") | not) then . + {runtime_evidence: {state: "unavailable", collection_errors: ["runner ended before source collector was available"]}} else . end' 2>/dev/null || printf '%s' "$SUMMARY")
fi
leave_verdict "$VERDICT" "$SUMMARY"

REPORTED=0
if carried; then
    # DELIVERED, by this layout's meaning: the verdict is where its
    # recorder reads it. Nothing below this line can lose it.
    REPORTED=1
    echo "gate-runner: verdict $VERDICT left in this log for the conductor to record on packet $GATE_RUN_JOB_ID - this runner writes nothing to the system of record"
elif report "$VERDICT" "$SUMMARY"; then
    REPORTED=1
else
    # THE OLD FALLBACK CLAIMED AN ALARM THAT CANNOT ALWAYS FIRE.
    #
    # It said "packet will go overdue (the alarm still works)". That
    # holds only while the packet is OPEN. The case that actually
    # burned us is the other one: a gate-run packet reused across
    # relaunches was already TERMINAL, so the step write was refused
    # AND no overdue can ever be raised against a closed packet. Both
    # channels went quiet together and the run looked like it never
    # happened.
    #
    # So the two cases are told apart and only one of them is
    # reassuring. Neither changes the exit status: this is a failure
    # to RECORD the result, not a failure of the gate, and reporting
    # a green gate as red is the confusion cf0021ae exists about.
    state=$(curl -sf -H "x-boss-user: $ACTOR" \
        "$JOBS_API/api/jobs/$GATE_RUN_JOB_ID" \
        | python3 -c 'import sys,json; print(json.load(sys.stdin).get("status","unknown"))' \
        2>/dev/null || echo unreachable)
    echo "WARN: verdict not recorded on packet $GATE_RUN_JOB_ID (packet status: $state)"
    case "$state" in
        open)
            echo "  The packet is still open, so it will go overdue and the alarm will fire."
            ;;
        unreachable)
            echo "  The jobs API could not be reached, so the packet state is unknown."
            echo "  If it was open it will go overdue; if it was not, this log is the only record."
            ;;
        *)
            echo "  THE PACKET IS ALREADY $state, SO NOTHING WILL GO OVERDUE AND NO ALARM"
            echo "  WILL FIRE."
            echo "  A terminal packet cannot accept a verdict on a STEP — file a fresh"
            echo "  gate-run packet rather than reusing one across relaunches (64cae7e9)."
            # BUT IT STILL ACCEPTS METADATA, so the verdict does not have
            # to die with this pod.
            #
            # The lines above have existed since 2026-08-27 and a green
            # run still evaporated on 2026-08-29 (1826ec9f), because a
            # pod log is not a record: the Job is reaped, `kubectl logs`
            # goes with it, and the packet says `lost` for a branch that
            # gated green. The step API refuses a frozen step and names
            # the job-metadata PATCH as the way to annotate instead —
            # verified 2026-08-30 that a CLOSED packet accepts it and
            # that other keys survive the merge.
            #
            # This records; it does not reopen. Reviving a terminal
            # packet would fight the freeze that makes receipts
            # trustworthy, which is why the packet asked for the verdict
            # to be RECOVERABLE rather than automatically re-applied.
            ORPHAN=$(python3 - "$SUMMARY" "$RECEIPT" "$(hostname)" <<'PY'
import json, sys
print(json.dumps({"orphaned_verdict": {
    "receipt": json.loads(sys.argv[1]),
    "receipt_path": sys.argv[2],
    "pod": sys.argv[3],
    "note": "the gate ran to a verdict, but its packet was already terminal "
            "so no step could take it. Recorded here rather than lost with "
            "the pod. The packet's own status is NOT evidence about this run.",
}}))
PY
            )
            if curl -sf -X PATCH -H "x-boss-user: $ACTOR" \
                 -H 'content-type: application/json' -d "$ORPHAN" \
                 "$JOBS_API/api/jobs/$GATE_RUN_JOB_ID/metadata" >/dev/null 2>&1; then
                echo "  RECOVERED: verdict written to the packet as metadata.orphaned_verdict."
            else
                echo "  AND THE METADATA WRITE FAILED TOO — this log is the only record."
            fi
            ;;
    esac
fi
# --- verdict delivery (end) ---

# WHY THE FAILING OUTPUT IS REPLAYED TO STDOUT. gate.log is written to
# /gate-target, which only the gate container mounts — not the postgres
# sidecar, not any later Job. When this container exits, the last reader
# of that file is gone. So a failure that cost an hour to produce left a
# receipt naming WHICH check failed and no way whatsoever to learn WHY.
#
# That is not hypothetical: three branches were called red by this rig
# and then passed every one of those same checks run by hand, and no
# theory could be tested because the evidence died with the pod
# (backlog 9c7ed804). A verdict nobody can explain is barely better
# than no verdict — it teaches the reader to distrust the gate.
#
# stdout is the one surface that outlives the container: `kubectl logs`
# serves a terminated pod for as long as the Job exists. gate.sh already
# brackets every check with `::group::gate: <name>` / `::endgroup::`, so
# the failure-detail block above replays exactly the sections that failed
# and nothing else. That distinction is the whole point — a full gate.log
# is mostly successful build chatter and dumping it whole would bury the
# three lines that matter.
#
# THIS IS A PRINTER NOW, not a second parser. The extraction moved up to
# the one block that also writes the receipt's `fails`, because "what did
# the failed checks say" is one fact and it was about to live twice
# (CLAUDE.md §9a). Its `|| tail` belt remains for the case where that
# block did not run at all; every case it DID handle — an unreadable
# receipt, a verdict with no failed check — writes its own explanation
# plus the raw tail into the file, so the fallback says why it fired.
if [ "$VERDICT" != green ]; then
    echo "=== gate-runner: replaying failed checks from gate.log ==="
    cat /gate-target/failed-checks.txt 2>/dev/null || tail -200 /gate-target/gate.log || true
    echo "=== end of failed-check replay ==="
fi

# --- seed housekeeping (begin) ---
# REFRESH THE SEED — the housekeeping that keeps parallel gates warm —
# AND EMPTY THE WORKSPACE. Both run AFTER the verdict is left, and only a
# run whose target is worth inheriting refreshes:
#
#   - GREEN only. A red run's target is usually fine (test failures
#     still compile), but a compile-error red would seed broken
#     workspace artifacts, and telling the cases apart buys nothing:
#     green near-tip runs happen many times a day.
#   - AT/NEAR main's tip, measured not felt: every car gates as
#     main + one change, so `rev-list --count HEAD..origin/main` is 0
#     in the common case and small when a train merged mid-gate. Past
#     2 the branch is stale-based and its target would seed the
#     distance to main into every later gate.
#   - NOT ALREADY CURRENT: a seed at this very head is not rewritten.
# The refresh itself - the exclusive non-blocking lock, the staged copy,
# the prune, the rename - is seed-refresh.sh's, ONE definition for both
# layouts (that file says why each part is there).
#
# WHERE IT RUNS IS THE LAYOUT'S (backlog 3e2c8ddc; design b4bf8bba). The
# conductor reads the verdict only once this container has ENDED, so on
# the old layout a green waited out its refresh and its workspace delete
# before the packet said so: 638 s of copy on gate-run 86dd2d48, about
# eight minutes of a delete in uninterruptible I/O on 4aad01a9 (82ffaff3).
# On the judged-init layout this container is an init container and the
# decision below is all it does: one line, `refresh <head>` or
# `skip <why>`, left where the seed-refresh container reads it, and then
# it ends on its verdict. The decision needs git and the branch's clone,
# so it is made here, before the end, in seconds; the helper takes no git
# and no branch file as code. A red ends nonzero, the helper never
# starts, and the EXIT trap empties the workspace here as before.
SEED_REFRESH_SH="$(dirname "${BASH_SOURCE[0]}")/seed-refresh.sh"
# Under the bootstrap (design 1d7a1669) this script runs from the gated
# sha's checkout, which holds no sibling: main's copy is the ConfigMap's.
[ -f "$SEED_REFRESH_SH" ] || SEED_REFRESH_SH=/repo-script/seed-refresh.sh

# PURE: the seed decision, as the one line the helper accepts. Its
# reasons go to the log; it never fails the script. Main was re-read
# before the receipt, where the fetch could be counted (9f3a6107).
seed_decision() {
    if [ ! -d "$SEED" ]; then echo "skip no-seed"; return 0; fi
    if [ "$VERDICT" != green ]; then echo "skip not-green"; return 0; fi
    if [ "${SEED_MAIN:-unread}" != fetched ]; then
        echo "gate-runner: seed not refreshed — could not re-fetch origin/main" >&2
        echo "skip fetch-failed"; return 0
    fi
    local behind
    # rev-list prints a count or fails (shallow clone, no merge base
    # within depth) — 999 makes "cannot measure" read as "too far".
    behind=$(git rev-list --count HEAD..origin/main 2>/dev/null || echo 999)
    case "$behind" in ''|*[!0-9]*) behind=999 ;; esac
    if [ "$behind" -gt 2 ]; then
        echo "gate-runner: seed not refreshed — HEAD is $behind commit(s) behind origin/main" >&2
        echo "skip behind-main"; return 0
    fi
    if [ "$(cat "$SEED/.seed-head" 2>/dev/null || true)" = "$HEAD_SHA" ]; then
        echo "gate-runner: seed already at $HEAD_SHA — not refreshed" >&2
        echo "skip already-current"; return 0
    fi
    if ! [[ "${HEAD_SHA:-}" =~ ^[0-9a-f]{40}$ ]]; then
        echo "skip no-head"; return 0
    fi
    echo "refresh $HEAD_SHA"
}

SEED_DECISION=$(seed_decision) || SEED_DECISION="skip decision-failed"
if judged_init && [ "$VERDICT" = green ] && [ "$REPORTED" = 1 ]; then
    if printf '%s\n' "$SEED_DECISION" > /gate-target/.seed-handoff 2>/dev/null; then
        HANDED_OFF=1
        echo "gate-runner: seed housekeeping handed to the seed-refresh container ($SEED_DECISION) — this container ends on its verdict"
    else
        echo "gate-runner: WARN: the seed handoff could not be written — this container empties its own workspace and the helper will say no-handoff"
    fi
else
    case "$SEED_DECISION" in
        refresh\ *)
            t0=$SECONDS
            # Each of refresh's exits by its own name: this read every
            # nonzero as "the lock or failed", so a seed already at this
            # head was logged as one or the other (backlog 010054b6).
            seed_rc=0
            bash "$SEED_REFRESH_SH" refresh "$HEAD_SHA" || seed_rc=$?
            case "$seed_rc" in
                0) echo "gate-runner: seed refreshed to $HEAD_SHA in $((SECONDS - t0))s" ;;
                2) echo "gate-runner: seed refresh skipped — another writer holds the seed lock — the previous seed stands" ;;
                3) echo "gate-runner: seed refresh skipped — the seed already at $HEAD_SHA stands" ;;
                4) echo "gate-runner: seed refresh skipped — a trial froze the seed" ;;
                *) echo "gate-runner: seed refresh failed (exit $seed_rc) after $((SECONDS - t0))s — the previous seed stands, or none does" ;;
            esac
            ;;
    esac
fi
# --- seed housekeeping (end) ---

tail -5 /gate-target/gate.log || true
echo "gate-runner: $GATE_BRANCH@${HEAD_SHA:0:10} -> $VERDICT"
# AN UNREPORTED VERDICT IS A FAILED RUN. This used to exit on the gate
# verdict alone, so a green gate whose report never landed left a Job
# reading Complete beside a packet that never closed - the exact shape
# a reader mistakes for "nothing happened here" (2026-09-07: four such
# Jobs, each hand-re-gated). The Job status is a claim about the RUN,
# and a run that could not record its result did not finish its job.
# Exit 75 (EX_TEMPFAIL), distinct from a red gate's 1, and one greppable
# line carrying everything the packet should have received. `boss gate
# --wait` already reads a failed Job with a silent packet as "read the
# log, this is NOT a red gate" - so the verdict is not mistaken for red,
# it is found.
if [ "$REPORTED" != 1 ]; then
    echo "gate-runner: UNREPORTED verdict=$VERDICT packet=$GATE_RUN_JOB_ID head=$HEAD_SHA receipt $SUMMARY"
    exit 75
fi
[ "$VERDICT" = green ]
