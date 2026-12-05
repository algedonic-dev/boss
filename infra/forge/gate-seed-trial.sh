#!/usr/bin/env bash
# gate-seed-trial.sh — freeze, check or thaw the gate seed for a width
# trial, through the tree's Job. The ops verb `gate-seed-trial`.
#
#   gate-seed-trial.sh <freeze|frozen|thaw> <40-hex head> <trial uuid>
#
# WHY IT EXISTS (backlog 4d3550a8; design f9cad6eb D2 and its amended D5,
# David 2026-11-27: "First the build lands the seed freeze ... then the
# six arms run"). D2 refreshes the gate seed to the trial's source head
# and then FREEZES it for all six arms, so no arm's green refreshes it and
# every arm starts from the same warm target. seed-refresh.sh has carried
# `freeze`, `frozen` and `thaw` since car 9c4ec971, and car 5c5a364b put
# the pod that runs them in the tree as infra/gate-runner/gate-seed-trial.yaml
# — the seed is the claim `gate`'s, which only a pod on the build node
# mounts. Nothing applied that file. This verb does, through the forge's
# ops_kubectl door, prove-gate-volume.sh's shape: one create of the
# tree's Job, a bounded wait, the pod's WHOLE log, and a verdict judged
# here again rather than trusted.
#
# THE BOUNDS, all before the one write (exit 78, nothing created):
#   - exactly three words: an action that is freeze, frozen or thaw (never
#     refresh or maintain, the gate's own — a caller who could name them
#     could refresh past a freeze), a 40-hex lowercase head, and a
#     lowercase UUID, the trial's protocol-experiment packet. The verb
#     file bounds the same three; the helper refuses any other shape too.
#   - the Job manifest carries exactly one code line per placeholder, and
#     gate-runner.yaml names the gate's image as one reference on the line
#     after its one `- name: gate` (backlog dafb35b4), which the pod runs in;
#   - no UNFINISHED gate-seed-trial Job stands: one still running may be
#     writing the freeze marker, and is never touched.
# No gate needs holding: the helper takes the seed's writer lock without
# waiting, so a refresh in progress makes it answer "lock busy" (exit 2),
# never a torn marker.
#
# IT REMOVES ONE JOB, AND ONLY A FINISHED PREVIOUS ONE (prove-gate-volume's
# rule). The name is fixed, so the API server refuses a second action
# while one stands, and a finished one keeps an hour of history
# (every_job_bounds_its_finished_history.rs) — longer than a trial waits
# between its freeze and an arm's check. So a previous Job standing
# Complete or Failed has its WHOLE log printed onto this run first, is
# deleted with DeleteOptions preconditions.uid, and is read back gone
# before anything is created.
#
# THE VERDICT IS THE POD'S OWN RESULT LINE, judged against the Job. The
# Job's script prints ONE `gate-seed-trial: RESULT action= head= trial=
# exit=` line carrying the helper's exit. Exactly one such line, naming
# this action, head and trial, with an exit the Job and the pod agree on,
# is an answer: 0 with the helper's own `seed-refresh: frozen|thawed
# <head> for trial <trial>` line is the effect; non-zero is FAILED with
# the helper's words above it. Anything else — no line, two, another
# trial, a garbled exit, a disagreement, a Job that never ran or could not
# be read — is CANNOT ANSWER: whether the seed is frozen is then unknown,
# and `frozen` reads it.
#
# NOTHING IS WRITTEN TO THE TRIAL'S PACKET. prove-gate-volume records its
# result as its own ops-request's output and effect, and so does this:
# the ops-request filed on the trial is the record. Writing the freeze
# onto the protocol-experiment packet is a later slice.
#
# Exit 78 is a refusal (nothing was created); exit 1 a helper that
# refused, or an answer this run could not read.
set -uo pipefail

ME=gate-seed-trial
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/lib/sor.sh
. "$HERE/../lib/sor.sh"
# shellcheck source=infra/estate/ops-credentials.sh
. "$HERE/../estate/ops-credentials.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

NS=boss-dev
JOB=gate-seed-trial
CONTAINER=seed-trial
MANIFEST="$HERE/../gate-runner/gate-seed-trial.yaml"
RUNNER="$HERE/../gate-runner/gate-runner.yaml"
POLL_S=5
MARGIN_S=60
UNREAD_MAX=6

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
unknown() { echo "$ME: CANNOT ANSWER — $*. Whether the seed is frozen for trial ${TRIAL:-?} is unknown; read it with gate-seed-trial frozen ${HEAD:-<head>} ${TRIAL:-<trial>}" >&2; exit 1; }
words() { tr '\n' ' ' < "$1" | cut -c1-600; }

# --- the three words ------------------------------------------------------
[ $# -eq 3 ] || refuse "usage: gate-seed-trial.sh <freeze|frozen|thaw> <40-hex head> <trial uuid> (got $# arguments) — nothing was created"
ACTION="$1"
HEAD="$2"
TRIAL="$3"
case "$ACTION" in
    freeze | frozen | thaw) ;;
    *) refuse "the action must be freeze, frozen or thaw, got '$ACTION' — refresh and maintain are the gate's own; nothing was created" ;;
esac
[[ "$HEAD" =~ ^[0-9a-f]{40}$ ]] \
    || refuse "the head must be the trial's 40-hex lowercase source sha, got '$HEAD' — nothing was created"
[[ "$TRIAL" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] \
    || refuse "the trial must be its protocol-experiment packet's full lowercase UUID, got '$TRIAL' — nothing was created"
command -v jq >/dev/null 2>&1 || fail "jq is not on PATH — the cluster's answers cannot be read, and nothing was created"

WORK="$(mktemp -d)" || fail "cannot make a scratch directory, and nothing was created"
trap 'rm -rf "$WORK"' EXIT

# --- what this checkout declares ------------------------------------------
[ -r "$MANIFEST" ] || refuse "this checkout carries no infra/gate-runner/gate-seed-trial.yaml — there is no declared trial Job to run"
DEADLINE="$(sed -n 's/^  activeDeadlineSeconds: *//p' "$MANIFEST")"
case "${DEADLINE:-empty}" in
    empty | *[!0-9]*) refuse "the trial manifest does not declare exactly one whole-second activeDeadlineSeconds (read: '$(printf '%s' "$DEADLINE" | tr '\n' ' ')')" ;;
esac
TTL="$(sed -n 's/^  ttlSecondsAfterFinished: *//p' "$MANIFEST")"
for p in ACTION HEAD ID IMAGE; do
    [ "$(grep -v '^ *#' "$MANIFEST" | grep -c "[\$]GATE_SEED_TRIAL_$p")" = 1 ] \
        || refuse "the trial manifest does not carry exactly one code line naming GATE_SEED_TRIAL_$p — its value cannot be filled in"
done
# THE GATE'S IMAGE, READ WHERE THE GATE NAMES IT (backlog dafb35b4): the
# line right after `- name: gate`, the line image-witness.py and
# prove-gate-volume.sh read. The trial pod runs in it — resident on the
# build node, the gate's bash and flock. Exactly one such line, holding
# one reference in characters a sed replacement cannot misread.
[ -r "$RUNNER" ] \
    || refuse "this checkout carries no infra/gate-runner/gate-runner.yaml — the gate's image, which the trial pod runs in, cannot be read"
GATE_IMAGE="$(awk '
    pending { if (index($0, ind "  image: ") == 1) { v = substr($0, length(ind) + 10); sub(/[ \t]+$/, "", v); print v } else { print "" }; pending = 0 }
    /^[ \t]*- name: gate[ \t]*$/ { match($0, /^[ \t]*/); ind = substr($0, 1, RLENGTH); pending = 1 }
    END { if (pending) print "" }
' "$RUNNER")"
[ "$(printf '%s\n' "$GATE_IMAGE" | wc -l)" = 1 ] \
    && [[ "$GATE_IMAGE" =~ ^[A-Za-z0-9.-]+(:[0-9]+)?/[A-Za-z0-9._/-]+(:[A-Za-z0-9._-]+|@sha256:[0-9a-f]{64})$ ]] \
    || refuse "infra/gate-runner/gate-runner.yaml does not name the gate's image as one reference on the line after its one '- name: gate' (read: '$(printf '%s' "$GATE_IMAGE" | tr '\n' ' ')') — the trial pod would not run in the gate's image"
# The action, head and trial matched the patterns above and the image the
# one before this, so none carries '|', '&' or '\' into the sed.
sed -e "s|[\$]GATE_SEED_TRIAL_ACTION|$ACTION|g" -e "s|[\$]GATE_SEED_TRIAL_HEAD|$HEAD|g" \
    -e "s|[\$]GATE_SEED_TRIAL_ID|$TRIAL|g" -e "s|[\$]GATE_SEED_TRIAL_IMAGE|$GATE_IMAGE|g" \
    "$MANIFEST" > "$WORK/job.yaml"
WAIT_S=$((DEADLINE + MARGIN_S))

# --- the door ---------------------------------------------------------------
if ! ready="$(ops_image_ready 2> "$WORK/door.err")"; then
    fail "the kubectl door cannot run: $(words "$WORK/door.err")— nothing was created"
fi
echo "$ME: kubectl image $ready" >&2
K="$(ops_kubectl)"

# kget <out-file> <kubectl get args…> — one bounded read into a file.
kget() {
    local out="$1"
    shift
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    $K get "$@" --request-timeout=20s > "$out" 2> "$WORK/k.err"
}

# job_log <job uid> <label> — print the WHOLE log of the newest pod of the
# Job with that uid (by its controller-uid label, so an earlier Job's pod
# is never read as this one's), into $LOG and indented onto stdout. Sets
# POD and EXIT_CODE ("" when unread).
job_log() {
    POD=""
    EXIT_CODE=""
    : > "$LOG"
    if kget "$WORK/jp.json" pods -n "$NS" -l "batch.kubernetes.io/controller-uid=$1" -o json && jq_doc_file "$WORK/jp.json"; then
        POD="$(jq -r '.items | sort_by(.metadata.creationTimestamp) | last | .metadata.name // empty' "$WORK/jp.json" 2>/dev/null)"
        EXIT_CODE="$(jq -r --arg p "$POD" '.items[] | select(.metadata.name == $p) | [.status.containerStatuses[]? | .state.terminated.exitCode | select(. != null)] | last // empty' "$WORK/jp.json" 2>/dev/null)"
    fi
    if [ -z "$POD" ]; then
        echo "$ME: $2 (Job uid $1) left no pod this run could read, so there is no log to print"
        return 0
    fi
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if $K logs "$POD" -n "$NS" -c "$CONTAINER" --request-timeout=20s > "$LOG" 2> "$WORK/logs.err"; then
        echo "$ME: $2's own output (the whole log of pod $POD):"
        sed 's/^/    /' "$LOG"
    else
        : > "$LOG"
        echo "$ME: the log of pod $POD ($2) could not be read: $(words "$WORK/logs.err")"
    fi
}
LOG="$WORK/log"

# --- no trial Job running; a finished one is captured and removed ----------
kget "$WORK/old.json" job "$JOB" -n "$NS" --ignore-not-found -o json \
    || fail "could not read Job $NS/$JOB: $(words "$WORK/k.err")— nothing was created"
STOOD="none"
if jq_doc_file "$WORK/old.json"; then
    OLD_UID="$(jq -r '.metadata.uid // empty' "$WORK/old.json" 2>/dev/null)"
    OLD_DONE="$(jq -r '[.status.conditions[]? | select((.type == "Complete" or .type == "Failed") and .status == "True") | .type] | first // empty' "$WORK/old.json" 2>/dev/null)"
    OLD_SAID="uid ${OLD_UID:-unread}, created $(jq -r '.metadata.creationTimestamp // "unread"' "$WORK/old.json" 2>/dev/null)"
    [ -n "$OLD_DONE" ] \
        || refuse "Job $NS/$JOB already stands and has NOT finished ($OLD_SAID) — it may still be writing the freeze marker, and this verb never touches a running trial Job. It ends by its deadline (${DEADLINE}s); run this again then"
    [ -n "$OLD_UID" ] \
        || fail "Job $NS/$JOB stands finished ($OLD_DONE) but its uid could not be read, so it cannot be removed safely — nothing was created"
    echo "$ME: a previous trial Job stands, finished $OLD_DONE ($OLD_SAID); its whole log is printed here before it is removed, because its ttlSecondsAfterFinished (${TTL:-unread}s) is what would otherwise have kept it"
    job_log "$OLD_UID" "the previous trial Job"
    jq -n --arg uid "$OLD_UID" '{kind: "DeleteOptions", apiVersion: "v1", propagationPolicy: "Background", preconditions: {uid: $uid}}' > "$WORK/del.json"
    read -r -a KI <<< "$(ops_kubectl --stdin)"
    if ! "${KI[@]}" delete --raw "/apis/batch/v1/namespaces/$NS/jobs/$JOB" -f - --request-timeout=30s \
            < "$WORK/del.json" > "$WORK/del.out" 2> "$WORK/del.err"; then
        fail "the delete of the previous trial Job $NS/$JOB (uid $OLD_UID) was refused or failed: $(words "$WORK/del.err")— a precondition refusal means another Job now holds the name; nothing was created"
    fi
    gone=""
    for _ in 1 2 3 4 5 6; do
        if kget "$WORK/back.json" job "$JOB" -n "$NS" --ignore-not-found -o json; then
            if ! jq_doc_file "$WORK/back.json"; then gone=1; break; fi
            [ "$(jq -r '.metadata.uid // empty' "$WORK/back.json" 2>/dev/null)" = "$OLD_UID" ] || { gone=1; break; }
        fi
        sleep "$POLL_S"
    done
    [ -n "$gone" ] \
        || fail "the previous trial Job $NS/$JOB (uid $OLD_UID) was deleted and is not read back gone — nothing was created; read it with kubectl -n $NS get job $JOB"
    echo "$ME: removed the previous trial Job $NS/$JOB (uid $OLD_UID; read back gone)"
    STOOD="the previous one (uid $OLD_UID, $OLD_DONE) captured and removed"
fi

# --- the one write ----------------------------------------------------------
echo "$ME: every bound holds — action $ACTION, head $HEAD, trial $TRIAL; no trial Job running ($STOOD). Creating Job $NS/$JOB from infra/gate-runner/gate-seed-trial.yaml."
echo "$ME: the trial pod runs in the gate's image $GATE_IMAGE, read from infra/gate-runner/gate-runner.yaml"
read -r -a KI <<< "$(ops_kubectl --stdin)"
if ! "${KI[@]}" create -f - -n "$NS" -o json --request-timeout=30s \
        < "$WORK/job.yaml" > "$WORK/created.json" 2> "$WORK/create.err"; then
    fail "the API server did not create Job $NS/$JOB: $(words "$WORK/create.err")— read it with kubectl -n $NS get job $JOB before running this again"
fi
UID_MADE="$(jq -r '.metadata.uid // empty' "$WORK/created.json" 2>/dev/null)"
[ -n "$UID_MADE" ] \
    || unknown "the create of Job $NS/$JOB answered success but gave no uid ($(head -c 200 "$WORK/created.json" | tr '\n' ' ')), so what it made cannot be told from another Job of that name"
echo "$ME: created Job $NS/$JOB (uid $UID_MADE); waiting up to ${WAIT_S}s (its own deadline of ${DEADLINE}s and ${MARGIN_S}s for the controller)"

# --- the wait ---------------------------------------------------------------
t0=$SECONDS
polls=0
dark=0
OUTCOME=""
WHY=""
while :; do
    waited=$((polls * POLL_S))
    [ $((SECONDS - t0)) -le "$waited" ] || waited=$((SECONDS - t0))
    if kget "$WORK/job.json" job "$JOB" -n "$NS" --ignore-not-found -o json; then
        dark=0
        if [ "$(jq -r '.metadata.uid // empty' "$WORK/job.json" 2>/dev/null)" != "$UID_MADE" ]; then
            OUTCOME=gone
            WHY="Job $NS/$JOB (uid $UID_MADE) was removed, or replaced, while this run waited on it"
            break
        fi
        state="$(jq -r '[.status.conditions[]? | select(.status == "True")] as $c
            | if ($c | map(select(.type == "Failed")) | length) > 0 then ($c | map(select(.type == "Failed"))[0] | "failed\t\(.reason // "?"): \(.message // "")")
              elif ($c | map(select(.type == "Complete")) | length) > 0 then "complete\t"
              else "running\t" end' "$WORK/job.json" 2>/dev/null)"
        case "$state" in
            complete*) OUTCOME=complete; WHY="the Job says Complete"; break ;;
            failed*) OUTCOME=failed; WHY="the Job's Failed condition says $(printf '%s' "$state" | cut -f2)"; break ;;
        esac
    else
        dark=$((dark + 1))
        if [ "$dark" -ge "$UNREAD_MAX" ]; then
            OUTCOME=dark
            WHY="the cluster could not be read $UNREAD_MAX times running ($(words "$WORK/k.err"))"
            break
        fi
    fi
    if [ "$waited" -ge "$WAIT_S" ]; then
        OUTCOME=timeout
        WHY="it had neither completed nor failed after ${waited}s, past its own deadline of ${DEADLINE}s"
        break
    fi
    sleep "$POLL_S"
    polls=$((polls + 1))
done

# --- the pod's own record: its WHOLE log ------------------------------------
POD=""
EXIT_CODE=""
: > "$LOG"
if [ "$OUTCOME" != dark ] && [ "$OUTCOME" != gone ]; then
    job_log "$UID_MADE" "the trial Job"
fi

# --- the verdict ------------------------------------------------------------
results="$(grep -c '^gate-seed-trial: RESULT ' "$LOG")"
[ "$results" = 1 ] \
    || unknown "Job $NS/$JOB ended as '${OUTCOME}' ($WHY), and its log carries $results RESULT lines, not one"
line="$(grep '^gate-seed-trial: RESULT ' "$LOG")"
[[ "$line" =~ ^gate-seed-trial:\ RESULT\ action=([a-z]+)\ head=([0-9a-f]{40})\ trial=([0-9a-f-]{36})\ exit=([0-9]{1,3})$ ]] \
    || unknown "its RESULT line is not one this verb can read: '$line'"
r_action="${BASH_REMATCH[1]}"
r_head="${BASH_REMATCH[2]}"
r_trial="${BASH_REMATCH[3]}"
r_exit="${BASH_REMATCH[4]}"
[ "$r_action $r_head $r_trial" = "$ACTION $HEAD $TRIAL" ] \
    || unknown "its RESULT line answers action $r_action, head $r_head, trial $r_trial — not the $ACTION, $HEAD, $TRIAL this run asked"
# The Job, the pod and the RESULT line must tell one story.
if [ "$r_exit" = 0 ]; then
    [ "$OUTCOME" = complete ] && [ "${EXIT_CODE:-unread}" = 0 ] \
        || unknown "its RESULT line reads exit=0, and the Job ended '$OUTCOME' ($WHY) with its pod's exit code '${EXIT_CODE:-unread}'"
else
    [ "$OUTCOME" = failed ] && [ "${EXIT_CODE:-unread}" = "$r_exit" ] \
        || unknown "its RESULT line reads exit=$r_exit, and the Job ended '$OUTCOME' ($WHY) with its pod's exit code '${EXIT_CODE:-unread}'"
    fail "the helper refused $ACTION of the seed at $HEAD for trial $TRIAL: exit $r_exit, its own words in the log above (2: a refresh held the seed lock — run it again; 1: the seed or its marker is not what this asked; 64: a value the helper would not take). The seed's freeze state is as it was"
fi
case "$ACTION" in
    freeze) WORD="FROZEN"; DID=frozen ;;
    frozen) WORD="STILL FROZEN"; DID=frozen ;;
    thaw) WORD="THAWED"; DID=thawed ;;
esac
said="seed-refresh: $DID $HEAD for trial $TRIAL"
[ "$(grep -cxF "$said" "$LOG")" = 1 ] \
    || unknown "its RESULT line reads exit=0, and its log does not carry the helper's own line '$said' exactly once"

echo "$ME: $WORD seed head $HEAD trial $TRIAL — the helper's own line reads seed-refresh: $DID $HEAD for trial $TRIAL, and its RESULT line exit=0 (Job $JOB, uid $UID_MADE, pod $POD)"
