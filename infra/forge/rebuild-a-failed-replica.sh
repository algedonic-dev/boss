#!/usr/bin/env bash
# rebuild-a-failed-replica.sh — delete ONE stuck, non-RW replica of ONE
# Longhorn volume whose every other copy is RW and healthy, so Longhorn
# rebuilds it fresh at the SAME count, through a rendered plan a passkey
# signs. The ops verbs `plan-a-failed-replica-rebuild` (--plan),
# `rebuild-a-failed-replica` and `read-a-replica-rebuild` (--read-back).
#
#   rebuild-a-failed-replica.sh --plan <volume> <replica>
#   rebuild-a-failed-replica.sh <volume> <replica> <plan-sha256>
#   rebuild-a-failed-replica.sh --read-back <volume>
#
# WHY IT EXISTS (backlog 776bcb59, 2026-11-04). The system of record's
# database volume, boss/pgdata-postgres-0 (Longhorn volume pvc-93e11a6e-…,
# 68 GiB, three replicas), has read robustness DEGRADED since 2026-10-30:
# its cp-2 replica r-1269eb6e sits in mode WO with the engine's rebuild
# status at 100 percent, state complete, not rebuilding, and healthyAt
# empty — it failed on 10-30 and never turned RW — while the other two
# replicas are RW and healthy on distinct nodes. It holds 96.1 GiB actual
# against the 68 GiB volume, and that is what filled cp-2's disk (estate
# alarm d661803b). Every volume door refused the shape: the retirement
# plan by its floor of 3 (3 -> 2, ops d050359b), the purge and move plans
# because the volume is not healthy. David, 2026-11-04: build the
# maintenance protocol and use it rather than a hand command.
#
# WHY A DELETE IS THE WHOLE FIX, as read from longhorn-manager v1.11.3 for
# this car (not pinned by a test here): the volume controller builds no
# replacement while the engine counts a rebuild in progress, and that
# count includes every replica the engine holds in mode WO — so a WO copy
# that never turns RW holds the volume degraded for ever. With that one
# object gone, N-1 replicas stand against a count of N, nothing is
# rebuilding and no failed copy is left to wait for, so Longhorn
# replenishes one. The declared count is NEVER changed by this verb.
#
# THE SHAPE is design 17835005's, as retire-volume-replica's: the verb
# file declares requires_approval and names plan-a-failed-replica-rebuild
# as its plan_verb, so the runner renders this script's --plan onto the
# request's approve step and hands the write sha256 of the SIGNED plan.
# The write re-renders and changes nothing unless today's plan hashes to
# it.
#
# THE BOUND is this script's, never a parameter beyond the two it checks:
#   * the volume is one pvc-<uuid> Longhorn holds in longhorn-system, and
#     the replica is one of ITS replicas, named <volume>-r-<8 hex>;
#   * the volume is attached, served by exactly ONE engine that reads
#     running, and holds exactly spec.numberOfReplicas = N replicas, none
#     being deleted, with N at least 3 — so at least two RW copies serve
#     the volume while the third is rebuilt;
#   * every replica BUT the named one is healthy as Longhorn counts it
#     (healthyAt set, failedAt empty, spec.active true) AND reads RW in the
#     engine's replicaModeMap, on N-1 distinct PLACES — distinct nodes,
#     or distinct disks for a volume whose placement rule allows two
#     copies on one node (lh_rule and lh_place, infra/lib/longhorn-ledger.sh,
#     read with the volume every time; backlog f50996f0: set-volume-placement
#     steered the system of record onto two disks of w-3, and a count by
#     node read that settled volume as a rebuild STALLED). A rule whose
#     settings do not read as true or false cannot answer;
#   * the named replica is the sole copy that is not: its engine mode is
#     not RW (WO, ERR, or absent from the map) and Longhorn does not count
#     it healthy;
#   * nothing is rebuilding now (no rebuildStatus entry of the engine
#     reads isRebuilding true): a WO copy mid-rebuild is a rebuild, not a
#     stall, and deleting it would throw that work away;
#   * the named copy has STALLED: the latest of its engine transition
#     time and its replica's failedAt, lastFailedAt and lastHealthyAt is
#     at least BOSS_REBUILD_STALL_S (default 3600) old. A replica with no
#     such mark has no history to judge a stall by, and is refused;
#   * robustness reads degraded — the state the one non-RW copy implies.
#
# THE PLAN (stdout; sha256 on stderr as `plan-sha256:`, since a hash
# cannot be inside what it hashes) names the volume and its uid, the
# engine, the count N and that it does not change, the replica to delete
# with its uid, node, disk, mode and history marks, the copies that
# remain, every step, and every replica with its uid. No clock reading is
# in the bytes — only that the stall bound was met, which stays true —
# so two renders of one state hash alike. The replicas and their uids are
# IN the bytes, so a second run of an applied plan re-renders to a
# refusal: at most once.
#
# THE WRITE, in this order, each step only when the one before held:
#   1. re-render; refuse (78, nothing written) unless it hashes to the
#      approved plan;
#   2. immediately before the delete, read the volume, its engine and its
#      replicas again and judge them against the plan: the same volume
#      uid, still attached and degraded, the count N, exactly ONE engine
#      and it the one the plan signed (name and uid) reading running,
#      exactly the planned replicas with the same uids, nodes, disks and
#      engine modes, the named one still not RW and not healthy, with the
#      history marks the plan signed (healthyAt, failedAt, lastHealthyAt,
#      lastFailedAt, its engine transition) unchanged and its latest mark
#      still past the stall bound at the render's clock, the others RW and
#      healthy on distinct nodes, nothing rebuilding, nothing deleting.
#      Any difference, or a read that cannot look, stops the run with
#      nothing deleted and names what moved. The engine is held because
#      the modes are its answer: a replacement engine, or the signed one
#      stopped with a cached replicaModeMap, passed this step until review
#      run 9b9e2275 (R1) showed it deleting; the history is held because
#      the stall is what the passkey signed: a fresh failure mark at this
#      read, a rebuild that just restarted, passed it until review run
#      ffd7de14 (R2) showed it deleting;
#   3. `kubectl delete --raw` of the named replica with
#      preconditions.uid set to the uid the plan signed, so a replica
#      recreated under the same name is not the one deleted;
#   4. for BOSS_REBUILD_START_S (default 300) watch the rebuild START:
#      the named replica gone (a terminating one is waited for, never
#      counted gone) and a new replica of the volume listed. A retained
#      copy that goes or stops reading RW and healthy stops the watch
#      loudly — there is nothing further this verb would do;
#   5. read back for BOSS_REBUILD_READBACK_S (default 1200): N replicas,
#      each healthy and RW, on N distinct places under the signed
#      placement rule, the retained ones the
#      same objects, spec.numberOfReplicas still N, robustness healthy,
#      the modes read from the one engine and it running (no_evidence).
#      Only then is the line the verb file declares as `effect` printed.
#      A rebuild that started and has not finished in the bound is one
#      of two things, said apart (backlog 090643a1): IN PROGRESS, exit
#      75, when Longhorn's replicas or rebuild progress moved within
#      BOSS_REBUILD_PROGRESS_S (default 600) — the line names the volume,
#      and a dispatcher rule files `read-a-replica-rebuild` (--read-back
#      below) to read it on to PROVEN or STALLED; or STALLED, exit 1,
#      when nothing moved that long. A volume that SETTLED — every copy
#      healthy and RW, nothing rebuilding, robustness healthy — and fails
#      only its placement count is neither: NOT PROVEN, settled, exit 1,
#      naming that clause. Either way the delete stands.
#
#   rebuild-a-failed-replica.sh --read-back <volume>
#
# is that follow-up read, READ-ONLY: the same three outcomes over the
# volume at its own declared count, for the same bounds.
#
# NO EVIDENCE IS NOT A PASS: a read that could not look is CANNOT ANSWER
# and exit 1, never a plan; a read that fails before the delete stops the
# run with nothing deleted. Exit 78 is a refusal (the request was wrong,
# or is no longer true).
set -uo pipefail

ME=rebuild-a-failed-replica
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# jq-1.6 can accept silence: every guard must first establish a document.
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"
# shellcheck source=infra/lib/sor.sh
. "$HERE/../lib/sor.sh"
# shellcheck source=infra/estate/ops-credentials.sh
. "$HERE/../estate/ops-credentials.sh"
# lh_healthy and lh_deleting: Longhorn's own replica predicates, one copy.
# shellcheck source=infra/lib/longhorn-ledger.sh
. "$HERE/../lib/longhorn-ledger.sh"

LH=longhorn-system
UUID_RE='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
VOL_RE="^pvc-${UUID_RE}\$"
REP_RE="^pvc-${UUID_RE}-r-[0-9a-f]{8}\$"

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
unread() { fail "CANNOT ANSWER — $* — an unread volume has no plan, and nothing was written"; }

PLAN=0
READ=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 2 ] || refuse "usage: rebuild-a-failed-replica.sh --plan <volume> <replica> — the plan takes the volume and the replica and nothing else"
elif [ "${1-}" = "--read-back" ]; then
    # The follow-up read (backlog 090643a1): the verb read-a-replica-rebuild.
    READ=1
    ME=read-a-replica-rebuild
    shift
    [ $# -eq 1 ] || refuse "usage: rebuild-a-failed-replica.sh --read-back <volume> — the read-back takes the volume and nothing else"
else
    [ $# -eq 3 ] || refuse "usage: rebuild-a-failed-replica.sh <volume> <replica> <plan-sha256> — this deletes only under an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-failed-replica-rebuild verb)"
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
VOL="$1"
REP="${2-}"
[[ "$VOL" =~ $VOL_RE ]] || refuse "the volume must be one Longhorn volume name, pvc-<uuid> in lower case, got '$VOL'"
if [ "$READ" -eq 0 ]; then
    [[ "$REP" =~ $REP_RE ]] || refuse "the replica must be one Longhorn replica name, <volume>-r-<8 hex> in lower case, got '$REP'"
    [ "${REP%-r-*}" = "$VOL" ] || refuse "the replica $REP is named for volume ${REP%-r-*}, not $VOL"
fi

STALL_S="${BOSS_REBUILD_STALL_S:-3600}"
START_S="${BOSS_REBUILD_START_S:-300}"
READBACK_S="${BOSS_REBUILD_READBACK_S:-1200}"
PROGRESS_S="${BOSS_REBUILD_PROGRESS_S:-600}"
POLL_S="${BOSS_REBUILD_POLL_S:-15}"
case "${STALL_S:-empty}${START_S:-empty}${READBACK_S:-empty}${PROGRESS_S:-empty}${POLL_S:-empty}" in
    *[!0-9]*) fail "BOSS_REBUILD_STALL_S, BOSS_REBUILD_START_S, BOSS_REBUILD_READBACK_S, BOSS_REBUILD_PROGRESS_S and BOSS_REBUILD_POLL_S must be whole seconds, got '$STALL_S', '$START_S', '$READBACK_S', '$PROGRESS_S' and '$POLL_S'" ;;
esac

command -v jq >/dev/null 2>&1 || fail "jq is not on PATH — Longhorn's answer cannot be read, and no evidence is not a plan"

WORK="$(mktemp -d)" || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# The kubectl image, present and pinned (a bounded pull, named when it
# fails), before any read.
if ! ready="$(ops_image_ready 2> "$WORK/door.err")"; then
    fail "the kubectl door cannot run: $(tr '\n' ' ' < "$WORK/door.err")"
fi
echo "$ME: kubectl image $ready" >&2
K="$(ops_kubectl)"

# A Kubernetes response is ONE typed document for the requested subject.
typed_doc_file() {
    jq_doc_file "$1" && jq -e -s --arg shape "$2" --arg vol "$VOL" '
        length == 1 and (.[0] | type == "object" and
            if $shape == "list" then
                (.items | type == "array" and all(.[]; type == "object"))
            elif $shape == "volume" then
                .metadata.name == $vol and
                (.spec | type == "object") and (.status | type == "object")
            else true end)
    ' "$1" >/dev/null
}

# read_all <prefix> — the volume, the replicas and the engines into
# $WORK/<prefix>-{vol,reps,engs}.json. Returns 1 with the reason in
# $WORK/<prefix>.why when a read could not look, 2 when the volume is not
# there; the caller decides whether that is a refusal or a stop.
read_all() {
    local p="$1" r res file shape
    : > "$WORK/$p.why"
    for r in "volumes.longhorn.io $VOL:vol:volume" "replicas.longhorn.io:reps:list" "engines.longhorn.io:engs:list"; do
        res="${r%%:*}"
        file="$WORK/$p-$(echo "$r" | cut -d: -f2).json"
        shape="${r##*:}"
        # shellcheck disable=SC2086 # K and res are words the door and this list print
        if ! $K get $res -n "$LH" -o json --request-timeout=30s > "$file" 2> "$WORK/$p.err"; then
            if [ "$shape" = volume ] && grep -q NotFound "$WORK/$p.err"; then
                echo "volumes.longhorn.io $VOL is not there ($(tr '\n' ' ' < "$WORK/$p.err"))" > "$WORK/$p.why"
                return 2
            fi
            echo "$res: $(tr '\n' ' ' < "$WORK/$p.err" | cut -c1-300)" > "$WORK/$p.why"
            return 1
        fi
        if ! typed_doc_file "$file" "$shape" 2>> "$WORK/$p.err"; then
            echo "$res did not read back as one $shape (its first 200 bytes: '$(head -c 200 "$file" | tr '\n' ' ')')" > "$WORK/$p.why"
            return 1
        fi
    done
    # The placement rule's four settings (lh_rule, longhorn-ledger.sh;
    # backlog f50996f0): whether this volume's copies count on distinct
    # nodes or on distinct disks. Read with the volume every time, so a
    # judgement never stands on a rule read at another moment.
    local s
    for s in allow-empty-disk-selector-volume allow-empty-node-selector-volume \
        replica-soft-anti-affinity replica-disk-soft-anti-affinity; do
        file="$WORK/$p-pl-$s.json"
        # shellcheck disable=SC2086 # K is one line the door prints to be word-split
        if ! $K get settings.longhorn.io "$s" -n "$LH" -o json --request-timeout=20s > "$file" 2> "$WORK/$p.err"; then
            echo "settings.longhorn.io $s: $(tr '\n' ' ' < "$WORK/$p.err" | cut -c1-300)" > "$WORK/$p.why"
            return 1
        fi
        if ! typed_doc_file "$file" setting 2>> "$WORK/$p.err"; then
            echo "settings.longhorn.io $s did not read back as one setting (its first 200 bytes: '$(head -c 200 "$file" | tr '\n' ' ')')" > "$WORK/$p.why"
            return 1
        fi
    done
    if ! jq -n '[inputs | {key: (.metadata.name // ""), value: (.value | tostring)}] | from_entries' \
        "$WORK/$p"-pl-*.json > "$WORK/$p-pl.json" 2> "$WORK/$p.err"; then
        echo "the placement settings would not parse: $(tr '\n' ' ' < "$WORK/$p.err" | cut -c1-200)" > "$WORK/$p.why"
        return 1
    fi
}

# facts <prefix> — one JSON object judged from the reads, into
# $WORK/<prefix>.json. The plan and every later read judge by this one
# program, so the write compares like with like.
FACTS_JQ='
def ts: if type == "string" and length > 0
        then (sub("\\.[0-9]+Z$"; "Z") | (try fromdateiso8601 catch null)) else null end;
def mode_in($m): $m[.metadata.name] // "absent";
def state_of: if lh_deleting then "being deleted" elif lh_failed then "failed"
              elif lh_healthy then "healthy"
              elif (.spec.healthyAt // "") != "" and lh_inactive then "healthy but not active"
              else "not healthy (healthyAt empty)" end;
$v[0] as $V
# The rule that says what counts as two copies (backlog f50996f0): null
# when its settings did not read as true or false, and then no count of
# places is evidence of anything (no_evidence; the plan cannot answer).
| lh_rule($V; $pl[0]) as $rule
| [$reps[0].items[] | select(.spec.volumeName == $vol)] | sort_by(.metadata.name) as $mine
| [$engs[0].items[] | select(.spec.volumeName == $vol)] as $E
| (if ($E | length) == 1 then $E[0] else null end) as $e
| (if $e == null then {} else ($e.status.replicaModeMap // {}) end) as $modes
| (if $e == null then {} else ($e.status.replicaTransitionTimeMap // {}) end) as $tt
| ([$mine[] | select(.metadata.name == $rep)] | .[0] // null) as $R
| [$mine[] | {name: .metadata.name, uid: (.metadata.uid // ""), node: (.spec.nodeID // ""),
              disk: (.spec.diskID // ""), mode: mode_in($modes), healthy: lh_healthy,
              deleting: lh_deleting, state: state_of,
              # The place the copy occupies under the rule, and how a
              # line names it: its node, or its node/disk.
              place: (if $rule == null then "" else lh_place($rule) end),
              where: (if $rule != null and $rule.place == "disk"
                      then "\(.spec.nodeID // "")/\(.spec.diskID // "")"
                      else (.spec.nodeID // "") end)}] as $all
| [$all[] | select(.name != $rep)] as $keep
| [$keep[] | select(.mode == "RW" and .healthy)] as $ok
| (if $R == null then null else
     ([$tt[$rep], $R.spec.failedAt, $R.spec.lastFailedAt, $R.spec.lastHealthyAt]
      | map(select(type == "string" and length > 0)) | max) end) as $since
| {vuid: ($V.metadata.uid // ""),
   rule: $rule,
   place: ($rule.place // null),
   place_word: ($rule.place_word // null),
   # Known places only: an unreported node or disk is "", and "" is no
   # place (review run f7c634e8, B1).
   distinct: ([$all[] | .place | select(. != "")] | unique | length),
   wheres: ([$all[] | select(.place != "") | .where] | unique),
   size: ($V.spec.size // "unreported"),
   current: ($V.spec.numberOfReplicas // null),
   claim: (($V.status.kubernetesStatus // {}) as $k
           | if ($k.pvcName // "") != "" then "\($k.namespace)/\($k.pvcName)" else "none" end),
   state: ($V.status.state // "unreported"),
   on: ($V.status.currentNodeID // ""),
   robustness: ($V.status.robustness // "unreported"),
   engines: ($E | length),
   engine: (if $e == null then null
            else {name: $e.metadata.name, uid: ($e.metadata.uid // ""),
                  state: ($e.status.currentState // "unreported")} end),
   rebuilding: [($e // {}) | (.status.rebuildStatus // {}) | to_entries[]
                | select(.value.isRebuilding == true) | .key],
   rebuild_progress: [($e // {}) | (.status.rebuildStatus // {}) | to_entries[]
                      | select(.value.isRebuilding == true)
                      | "\(.key) at \(.value.progress // "?")% copied"],
   # What a read-back watches MOVE (backlog 090643a1): the name, mode,
   # health and deletion of every replica, and the state and progress of
   # every rebuild entry of the engine. Two reads that differ here are a
   # rebuild still under way; a signature that stands still for
   # BOSS_REBUILD_PROGRESS_S is a stall.
   moving: ([$all[] | "\(.name) \(.mode) \(.healthy) \(.deleting)"]
            + [($e // {}) | (.status.rebuildStatus // {}) | to_entries[]
               | "\(.key) \(.value.isRebuilding) \(.value.state // "") \(.value.progress // "")"]
            | join("; ")),
   n: ($all | length),
   all: $all,
   assigned: all($all[]; .uid != "" and .node != "" and .disk != ""),
   deleting: [$all[] | select(.deleting) | .name],
   keep: [$keep[] | {name, uid, node, disk}],
   keep_ok: ($ok | length),
   keep_distinct: ([$ok[] | .place | select(. != "")] | unique | length),
   keep_places: ([$keep[] | .where] | sort),
   keep_bad: [$keep[] | select((.mode == "RW" and .healthy) | not)
              | "\(.name) on \(.node) (mode \(.mode), \(.state))"],
   replicas: [$all[] | "replica \(.name) (uid \(.uid)) on \(.node) (disk \(.disk)): mode \(.mode), \(.state)\(if .name == $rep then " — TO REBUILD" else "" end)"],
   rep: (if $R == null then null else
         ($all[] | select(.name == $rep)) + {
           healthy_at: ($R.spec.healthyAt // ""), failed_at: ($R.spec.failedAt // ""),
           last_healthy_at: ($R.spec.lastHealthyAt // ""), last_failed_at: ($R.spec.lastFailedAt // ""),
           transition: ($tt[$rep] // ""),
           since: $since,
           age: (($since | ts) as $s | if $s == null then null else $now - $s end)} end)}
'
facts() {
    jq -n --arg vol "$VOL" --arg rep "$REP" --argjson now "$NOW" \
        --slurpfile v "$WORK/$1-vol.json" \
        --slurpfile reps "$WORK/$1-reps.json" \
        --slurpfile engs "$WORK/$1-engs.json" \
        --slurpfile pl "$WORK/$1-pl.json" \
        "$LONGHORN_LEDGER_JQ$FACTS_JQ" > "$WORK/$1.json" 2> "$WORK/$1.err"
}

# render — read Longhorn now, apply the bounds, and write the plan to
# $WORK/plan. Sets N and REP_UID. Nothing in the bytes is a clock.
render() {
    NOW="$(date -u +%s)"
    case "${NOW:-empty}" in *[!0-9]*) fail "the clock did not read as whole seconds ('$NOW')" ;; esac
    read_all plan
    case $? in
        0) ;;
        2) refuse "$(cat "$WORK/plan.why")" ;;
        *) unread "$(cat "$WORK/plan.why")" ;;
    esac
    facts plan || unread "Longhorn's answer would not parse: $(tr '\n' ' ' < "$WORK/plan.err")"
    local f="$WORK/plan.json" rob
    q() { jq -r "$1" "$f"; }
    N="$(q '.current // "none"')"
    case "$N" in '' | *[!0-9]*) unread "volume $VOL reports no spec.numberOfReplicas ('$N')" ;; esac
    [ "$(q '.rule != null')" = true ] \
        || unread "the placement settings did not read as true or false: $(jq -c . "$WORK/plan-pl.json") — no rule says whether the copies of $VOL count on nodes or on disks"
    WORD="$(q .place_word)"
    PLACE="$(q .place)"
    [ "$(q '.rep != null')" = true ] \
        || refuse "$REP is not a replica of $VOL — its replicas are: $(q '.replicas | join("; ")')"
    [ "$(q .assigned)" = true ] \
        || unread "a replica of $VOL reports no uid, node or disk: $(q '.replicas | join("; ")')"
    [ "$(q .state)" = attached ] \
        || refuse "$VOL is $(q .state), not attached — only an attached volume's engine reports the modes this rebuild stands on"
    [ "$(q .engines)" = 1 ] \
        || refuse "$VOL has $(q .engines) engines — exactly one engine must say which copies are RW (two is a live migration, none is detached)"
    [ "$(q .engine.state)" = running ] \
        || refuse "$VOL's engine $(q .engine.name) reads $(q .engine.state), not running — its replica modes are not a current answer"
    [ "$(q .n)" = "$N" ] \
        || refuse "$VOL declares spec.numberOfReplicas $N and has $(q .n) replica(s) — a count its replicas do not match is not the stuck-copy shape this verb rebuilds: $(q '.replicas | join("; ")')"
    [ "$(q '.deleting | length')" -eq 0 ] \
        || refuse "$(q '.deleting | join(", ")') is being deleted already — a volume mid-removal is no volume to remove from: $(q '.replicas | join("; ")')"
    [ "$N" -ge 3 ] \
        || refuse "$VOL declares $N replicas — deleting one would leave fewer than two RW copies serving it while the replacement builds; this verb needs at least 3"
    [ "$(q .rep.mode)" != RW ] \
        || refuse "$REP reads RW in the engine — it serves the volume; this verb rebuilds only a copy that is not RW: $(q '.replicas | join("; ")')"
    [ "$(q .rep.healthy)" = false ] \
        || refuse "Longhorn counts $REP healthy (healthyAt set, failedAt empty, active) — it is not the failed copy: $(q '.replicas | join("; ")')"
    if [ "$(q .keep_ok)" != "$((N - 1))" ] || [ "$(q .keep_distinct)" != "$((N - 1))" ]; then
        refuse "every replica of $VOL but $REP must read RW and healthy, one per $PLACE, or $REP is not the sole failed copy and deleting it costs more than it rebuilds — $(q .keep_ok) of $((N - 1)) do, on $(q .keep_distinct) distinct $PLACE(s); not RW and healthy: $(jq -r --arg p "$PLACE" '.keep_bad | if . == [] then "none (two share a \($p))" else join("; ") end' "$f")"
    fi
    [ "$(q '.rebuilding | length')" -eq 0 ] \
        || refuse "the engine reads a rebuild in progress ($(q '.rebuilding | join(", ")')) — a copy being rebuilt is not stalled, and deleting it throws that work away"
    rob="$(q .robustness)"
    [ "$rob" = degraded ] \
        || refuse "$VOL reads robustness $rob — one non-RW copy beside RW ones reads degraded, so this is not the state the plan was written for"
    [ "$(q '.rep.since // ""')" != "" ] \
        || refuse "$REP has no engine transition time and no failedAt, lastFailedAt or lastHealthyAt — no history to judge a stall by"
    local age
    age="$(q '.rep.age // "none"')"
    case "$age" in '' | *[!0-9-]*) unread "$REP's latest mark '$(q .rep.since)' did not read as a time" ;; esac
    [ "$age" -ge "$STALL_S" ] \
        || refuse "$REP has been in mode $(q .rep.mode) only since $(q .rep.since), ${age}s ago — under the stall bound of ${STALL_S}s (BOSS_REBUILD_STALL_S); a rebuild may still finish by itself"
    REP_UID="$(q .rep.uid)"
    {
        echo "plan: rebuild-a-failed-replica"
        echo "volume: $VOL (uid $(q .vuid))"
        echo "claim: $(q .claim)"
        echo "size: $(q .size) bytes"
        echo "state: attached$( [ -n "$(q .on)" ] && echo " on $(q .on)")"
        echo "robustness: degraded"
        echo "engine: $(q .engine.name) (uid $(q .engine.uid)), running, no rebuild in progress"
        echo "numberOfReplicas: $N -> $N — unchanged: this verb never changes the declared count"
        echo "rebuild: replica $REP (uid $REP_UID) on $(q .rep.node) (disk $(q .rep.disk)): mode $(q .rep.mode), $(q .rep.state) — healthyAt '$(q .rep.healthy_at)', failedAt '$(q .rep.failed_at)', lastHealthyAt '$(q .rep.last_healthy_at)', lastFailedAt '$(q .rep.last_failed_at)', engine transition '$(q .rep.transition)'"
        echo "stalled: not RW since $(q .rep.since) at the latest, past the stall bound of ${STALL_S}s"
        echo "remain: $((N - 1)) RW healthy replicas on $((N - 1)) $WORD ($(q '.keep_places | join(", ")'))"
        echo "placement: $(q '.rule | "diskSelector \(.sel | tojson), same-node copies \(if .node_soft then "allowed" else "refused" end), same-disk copies \(if .disk_soft then "allowed" else "refused" end) — copies count on \(.place_word)"')"
        echo "step 1: re-render this plan; nothing is written unless it hashes to the approved one"
        echo "step 2: immediately before the delete, re-read the volume, its engine and its replicas: volume uid $(q .vuid) still attached and degraded, spec.numberOfReplicas $N, the one engine still $(q .engine.name) (uid $(q .engine.uid)) and running, exactly the replicas below with their uids, nodes, disks and modes, $REP still not RW and not healthy with its history marks as signed above and still past the stall bound of ${STALL_S}s, every other RW and healthy on $WORD, the placement rule as above, no rebuild in progress, none deleting — any difference or unread answer stops the run with nothing deleted"
        echo "step 3: kubectl delete --raw /apis/longhorn.io/v1beta2/namespaces/$LH/replicas/$REP with preconditions.uid $REP_UID — that object and no other; the count stays $N, so Longhorn builds one replacement"
        echo "step 4: watch for up to ${START_S}s: $REP gone and one new replica of $VOL listed, the retained replicas still RW and healthy"
        echo "step 5: read back for up to ${READBACK_S}s: $N replicas, each healthy and RW, on $N $WORD, the retained replicas the same objects, spec.numberOfReplicas $N, robustness healthy"
        echo "placement: which node and disk the replacement lands on is Longhorn's scheduler's choice, not this plan's"
        echo
        echo "== replicas of $VOL ($(q .n)) =="
        q '.replicas[]'
    } > "$WORK/plan"
    cp "$f" "$WORK/planned.json"
}

# no_evidence <facts file> — why a read-back's read is no evidence of the
# rebuild either way, on stdout, or nothing when it is. Both proofs (step
# 5 and --read-back) ask it first, so neither can say PROVEN from a read
# that could not see:
#   * a replica's uid, node or disk unreported — facts maps it to "", and
#     "" counted as one more distinct node (review run f7c634e8, B1);
#   * no single RUNNING engine — the modes the proof reads RW are that
#     engine's answer, and a stopped one keeps its last replicaModeMap
#     cached: a stopped engine beside RW modes read PROVEN, exit 0, and
#     ended the follow-up chain with no alarm (review run 950a5222, B1).
#     The plan refuses the same engine for the same reason.
no_evidence() {
    jq -r --arg vol "$VOL" '
        if .assigned != true then
            "a replica of \($vol) reports no uid, node or disk: \(.replicas | join("; "))"
        elif .rule == null then
            "the placement settings did not read as true or false — no rule says whether the copies of \($vol) count on nodes or on disks"
        elif .engines != 1 then
            "\($vol) has \(.engines) engines, not exactly one running — no engine answers which copies are RW, so their recorded modes are not a current answer"
        elif (.engine.state // "") != "running" then
            "the engine \(.engine.name) of \($vol) reads \(.engine.state), not running — its cached replica modes are not a current answer"
        else empty end' "$1"
}

# settled_why <facts file> — on stdout, when a read that could look and
# did not prove is SETTLED, failing nothing but its placement: the count
# matches, every copy reads healthy and RW from the one running engine,
# none is being deleted, nothing is rebuilding and robustness reads
# healthy, yet the copies stand on fewer distinct places than the count.
# Nothing, otherwise. Such a volume is not a rebuild still moving and not
# a rebuild that stopped: the answer says the clause it fails, by name
# (backlog f50996f0; alarm b39b6c18 read a finished volume as STALLED).
SETTLED=""
settled_why() {
    jq -r --arg vol "$VOL" '
        if (.current | type == "number") and .n == .current and .assigned and .rule != null
           and .engines == 1 and .engine.state == "running"
           and all(.all[]; .mode == "RW" and .healthy and (.deleting | not))
           and (.rebuilding | length) == 0 and .robustness == "healthy"
           and .distinct != .current
        then "every copy of \($vol) reads healthy and RW, nothing is rebuilding and robustness reads healthy, but its \(.n) copies stand on \(.distinct) \(.place_word) (\(.wheres | join(", "))) and its placement rule counts \(.place_word)"
        else empty end' "$1"
}

# at_the_bound <elapsed> <moved-at> <read-ok 0|1> <why> <after> — the
# read-back reached its bound and nothing proved the effect. THREE
# outcomes, never one (backlog 090643a1): IN PROGRESS, exit 75 — the
# estate's not-yet, which no judge reads as a failure — when what the
# read-back watches (`moving` in the facts) changed within
# BOSS_REBUILD_PROGRESS_S; STALLED, exit 1, when it stood still that long;
# CANNOT ANSWER, exit 1, when the last read could not look, because no
# evidence is neither. Proven is the caller's own read, before this.
# <after> closes a failure: what stands, and what reads the volume next.
at_the_bound() {
    local elapsed="$1" quiet ok="$3" why="$4" after="$5"
    quiet=$(($(date -u +%s) - $2))
    [ "$ok" = 1 ] \
        || fail "CANNOT ANSWER — the rebuild of $VOL is NOT proven after ${elapsed}s and the last read could not look: $why. $after"
    # A volume that finished — every copy healthy and RW, nothing
    # rebuilding — and fails only its placement is neither in progress
    # nor stalled: the answer names the one clause (backlog f50996f0,
    # alarm b39b6c18 called such a volume STALLED). SETTLED is the last
    # read's settled_why.
    if [ -n "$SETTLED" ]; then
        fail "NOT PROVEN, settled: $SETTLED (after ${elapsed}s). $after"
    fi
    if [ "$quiet" -lt "$PROGRESS_S" ]; then
        echo "$ME: IN PROGRESS — volume $VOL is still rebuilding after ${elapsed}s, last moved ${quiet}s ago: $why — not yet proven; nothing more is written, and read-a-replica-rebuild $VOL reads it again"
        exit 75
    fi
    fail "STALLED: the rebuild of $VOL has not moved for ${quiet}s (BOSS_REBUILD_PROGRESS_S ${PROGRESS_S}s) and is NOT proven after ${elapsed}s: $why. $after"
}

# --read-back <volume>: the verb read-a-replica-rebuild (backlog
# 090643a1). READ-ONLY. ops-request d326b6c7 deleted the stalled copy of
# the system of record's 73 GB volume, watched Longhorn start the
# replacement, read back for its 1200 s bound and answered FAILED while
# the copy was still being written; it read healthy by 22:50Z, 21 to 37
# minutes end to end (~35 MB/s), and the request had closed, so nothing
# in the record proved it and the conductor re-measured by hand. A write
# that answers IN PROGRESS now names its volume, and the dispatcher rule
# rebuild-a-failed-replica-in-progress-files-its-read-back files this
# read of it; this read answering IN PROGRESS again files the next
# (read-a-replica-rebuild-in-progress-reads-it-again), and the chain ends
# on PROVEN or on STALLED, whose exit 1 the same rule files as an alarm.
#
# PROVEN is the volume at its own declared count N: N replicas, each
# healthy and RW as its one RUNNING engine reports them, on N distinct
# places under its placement rule (nodes, or disks where two copies may
# share a node), robustness healthy; a read that cannot see that much cannot
# answer (no_evidence). It knows no
# plan, so it holds the volume to its spec, which the write never
# changes. It writes nothing, ever.
read_back() {
    local start moved last_sig="" sig ok why f="$WORK/rb.json" rc gap
    start="$(date -u +%s)"
    moved="$start"
    while :; do
        NOW="$(date -u +%s)"
        ok=0
        SETTLED=""
        read_all rb
        rc=$?
        if [ "$rc" = 2 ]; then
            refuse "$(cat "$WORK/rb.why")"
        elif [ "$rc" != 0 ]; then
            why="$(cat "$WORK/rb.why")"
        elif ! facts rb; then
            why="Longhorn's answer would not parse: $(tr '\n' ' ' < "$WORK/rb.err" | cut -c1-200)"
        else
            ok=1
            sig="$(jq -r .moving "$f")"
            if [ "$sig" != "$last_sig" ]; then
                last_sig="$sig"
                moved="$(date -u +%s)"
            fi
            # An unseen placement or a stopped engine is no evidence
            # either way: the read cannot answer (no_evidence, reviews
            # f7c634e8 and 950a5222).
            if ! gap="$(no_evidence "$f")"; then
                ok=0
                why="the evidence check would not compute over Longhorn's answer"
            elif [ -n "$gap" ]; then
                ok=0
                why="$gap"
            elif jq_doc_file "$f" && jq -e '(.current | type == "number") and .current >= 1
                      and .n == .current and .assigned
                      and .engines == 1 and .engine.state == "running"
                      and all(.all[]; .mode == "RW" and .healthy and (.deleting | not))
                      and .distinct == .current
                      and .robustness == "healthy"' "$f" > /dev/null; then
                echo "$ME: $VOL has $(jq -r .n "$f") healthy RW replicas on $(jq -r .n "$f") $(jq -r .place_word "$f") ($(jq -r '.wheres | join(", ")' "$f")) — spec.numberOfReplicas=$(jq -r .current "$f"), robustness healthy: the rebuild is proven (after $(($(date -u +%s) - start))s)"
                exit 0
            else
                why="spec.numberOfReplicas $(jq -r .current "$f"), robustness $(jq -r .robustness "$f"), replicas $(jq -r '[.all[] | "\(.name) on \(.where) (mode \(.mode), \(.state))"] | if . == [] then "none" else join(", ") end' "$f"); rebuilding: $(jq -r '.rebuild_progress | if . == [] then "none" else join(", ") end' "$f")"
                SETTLED="$(settled_why "$f")"
            fi
        fi
        elapsed=$(($(date -u +%s) - start))
        if [ "$elapsed" -ge "$READBACK_S" ]; then
            at_the_bound "$elapsed" "$moved" "$ok" "$why" "Nothing was written; read the volume with read-volume-replica-history"
        fi
        sleep "$POLL_S"
    done
}
if [ "$READ" -eq 1 ]; then
    read_back
fi

render
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"

if [ "$PLAN" -eq 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write --------------------------------------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    refuse "today's plan for $VOL (above) hashes to $HASH, not the approved plan $APPROVED — its replicas, their modes or uids, the engine or the count moved since the plan was signed (or this plan already ran). Nothing was changed; render and approve it again"
fi
cat "$WORK/plan"
echo
echo "$ME: plan $APPROVED still holds — deleting replica $REP of $VOL so Longhorn rebuilds it: numberOfReplicas $N unchanged"

# observe <prefix> — read and judge now against the plan into
# $WORK/<prefix>-judged.json. Returns 1 with the reason in
# $WORK/<prefix>.why when the reads or the judgement could not look.
observe() {
    read_all "$1" || return 1
    if ! facts "$1"; then
        echo "Longhorn's answer would not parse: $(tr '\n' ' ' < "$WORK/$1.err" | cut -c1-200)" > "$WORK/$1.why"
        return 1
    fi
    if ! jq --slurpfile p "$WORK/planned.json" --argjson stall "$STALL_S" '
        def eng: if . == null then "no single engine"
                 else "engine \(.name) (uid \(.uid)) \(.state)" end;
        def reps: map("\(.name) (uid \(.uid)) on \(.node) disk \(.disk) mode \(.mode)") | join("; ");
        def shown: if . == "" then "empty" else . end;
        $p[0] as $p
        | ($p.keep | map(.uid)) as $kept
        | ([.all[] | .uid]) as $uids
        | [.all[] | select(.uid as $u | ($kept | index($u)) != null)] as $still
        | [.all[] | select(.uid as $u | ($p.all | map(.uid) | index($u)) == null)] as $new
        | {vuid_same: (.vuid == $p.vuid),
           spec: .current,
           robustness: .robustness,
           rep_gone: (($uids | index($p.rep.uid)) == null),
           kept_all: (($still | length) == ($kept | length)),
           kept_same: (([$still[] | {name, uid, node, disk}] | sort_by(.uid))
                       == ($p.keep | sort_by(.uid))),
           kept_unwell: [$still[] | select(.mode != "RW" or (.healthy | not) or .deleting)
                         | "\(.name) on \(.node) (mode \(.mode), \(.state))"],
           kept_gone: [$p.keep[] | select(.uid as $u | ($uids | index($u)) == null) | .name],
           new: [$new[] | {name, node, mode, healthy, state}],
           n: (.all | length),
           all_ok: all(.all[]; .mode == "RW" and .healthy and (.deleting | not)),
           # Known places only, counted by the placement rule of the volume
           # (facts: distinct nodes or distinct disks, backlog f50996f0);
           # an unreported node or disk is "" and "" is no place (review
           # run f7c634e8, B1). The rule itself is held to the signed one.
           distinct: .distinct,
           wheres: .wheres,
           rule_same: (.rule != null and .rule == $p.rule),
           names: [.all[] | "\(.name) on \(.where) (mode \(.mode), \(.state))"],
           # The plan exactly as signed, re-judged: what step 2 asks. Each
           # fact that moved is named, so a stop says what it stopped on.
           # The ENGINE is held to the one the plan signed — its name, its
           # uid and running — because the replica modes the plan stands
           # on are the answer of that engine: a replacement engine, or
           # the signed one stopped with its last replicaModeMap still
           # cached, is not the basis the passkey approved (review run
           # 9b9e2275, R1). The modes themselves are held as signed, and
           # so are the attached state and the robustness of the volume.
           drift: [
             (if .vuid != $p.vuid then "volume uid \(.vuid), signed \($p.vuid)" else empty end),
             (if .state != $p.state then "volume \(.state), signed \($p.state)" else empty end),
             (if .robustness != $p.robustness then "robustness \(.robustness), signed \($p.robustness)" else empty end),
             (if .current != $p.current then "spec.numberOfReplicas \(.current), signed \($p.current)" else empty end),
             (if .engines != 1 then "\(.engines) engines, signed exactly one" else empty end),
             (if .engine != $p.engine or (.engine.state // "") != "running"
              then "\(.engine | eng), signed \($p.engine | eng)" else empty end),
             (if ([.all[] | {name, uid, node, disk, mode}] != [$p.all[] | {name, uid, node, disk, mode}])
              then "replicas \(.all | reps), signed \($p.all | reps)" else empty end),
             (if (.rep.mode // "RW") == "RW" or (.rep.healthy // false)
              then "\($p.rep.name) no longer reads not-RW and not healthy (mode \(.rep.mode // "absent"), \(.rep.state // "not listed"))" else empty end),
             (if .rule != $p.rule
              then "placement rule \(if .rule == null then "unread" else "counts \(.rule.place_word) (diskSelector \(.rule.sel | tojson))" end), signed counting \($p.rule.place_word) (diskSelector \($p.rule.sel | tojson))" else empty end),
             (if .keep_ok != ($p.current - 1) or .keep_distinct != ($p.current - 1)
              then "retained RW and healthy: \(.keep_ok) on \(.keep_distinct) \($p.rule.place_word), signed \($p.current - 1)" else empty end),
             (if (.rebuilding | length) > 0 then "rebuild in progress (\(.rebuilding | join(", ")))" else empty end),
             (if (.deleting | length) > 0 then "being deleted: \(.deleting | join(", "))" else empty end),
             # The HISTORY of the named copy as the plan signed it, and the
             # stall bound the plan says was met, re-applied at the same
             # clock. Review run ffd7de14 (R2): a fresh lastFailedAt landing
             # only at this read (a rebuild that just restarted) moved none
             # of the facts above, and the copy was deleted under a stall
             # the passkey signed and the record no longer held.
             ((.rep // {}) as $r | $p.rep as $s
              | [["healthyAt", "healthy_at"], ["failedAt", "failed_at"],
                 ["lastHealthyAt", "last_healthy_at"], ["lastFailedAt", "last_failed_at"],
                 ["engine transition", "transition"]][]
              | . as [$field, $k]
              | ($r[$k] // "") as $mark
              | if $mark != $s[$k]
                then "\($s.name) \($field) \($mark | shown), signed \($s[$k] | shown)" else empty end),
             (if (.rep.age // null) == null or .rep.age < $stall
              then "\($p.rep.name) latest mark \(.rep.since // "none") is \(.rep.age // "no")s old, under the stall bound of \($stall)s the plan signed as met"
              else empty end)
           ]}
        | .as_planned = (.drift == [])
        ' "$WORK/$1.json" > "$WORK/$1-judged.json" 2> "$WORK/$1.err" \
        || ! jq_doc_file "$WORK/$1-judged.json"; then
        echo "the judgement would not compute: $(tr '\n' ' ' < "$WORK/$1.err" | cut -c1-200)" > "$WORK/$1.why"
        return 1
    fi
}
j() { jq -r "$1" "$WORK/$2-judged.json"; }
none() { j "$1 | if type == \"array\" then (map(tostring) | join(\", \")) else tostring end | if . == \"\" then \"none\" else . end" "$2"; }

# --- step 2: the identities, straight before the delete ----------------------
observe pre || fail "the read straight before the delete could not look ($(cat "$WORK/pre.why")) — $REP is NOT deleted and nothing was written. Read the volume again with plan-a-failed-replica-rebuild"
[ "$(j .as_planned pre)" = true ] \
    || fail "between the plan's read and the delete, $VOL moved off the signed plan: $(j '.drift | join("; ")' pre) — $REP is NOT deleted and nothing was written. Read the volume again with plan-a-failed-replica-rebuild"

# --- step 3: delete exactly the planned object -------------------------------
K_IN="$(ops_kubectl --stdin)"
jq -cn --arg uid "$REP_UID" '{apiVersion: "v1", kind: "DeleteOptions", preconditions: {uid: $uid}}' > "$WORK/delete-options.json" \
    || fail "the delete options would not render — $REP is NOT deleted"
# shellcheck disable=SC2086 # K_IN is one line the door prints to be word-split
if ! $K_IN delete --raw "/apis/longhorn.io/v1beta2/namespaces/$LH/replicas/$REP" -f - --request-timeout=20s \
    < "$WORK/delete-options.json" > "$WORK/delete.out" 2> "$WORK/delete.err"; then
    sed 's/^/    /' "$WORK/delete.err" >&2
    fail "kubectl delete of $REP (preconditions.uid $REP_UID) did not succeed (its words above) — spec.numberOfReplicas is $N and nothing else was written; read the volume again with plan-a-failed-replica-rebuild"
fi
echo "$ME: deleted $REP (uid $REP_UID) — watching up to ${START_S}s for it to go and for Longhorn to start one replacement"

# --- step 4: the rebuild starts ------------------------------------------------
start="$(date -u +%s)"
while :; do
    if observe start; then
        if [ "$(j '.kept_gone | length' start)" -gt 0 ] || [ "$(j '.kept_unwell | length' start)" -gt 0 ]; then
            fail "after $REP was deleted, a retained copy of $VOL went or stopped reading RW and healthy (gone: $(none .kept_gone start); not RW and healthy: $(none .kept_unwell start)) — replicas now $(none .names start). Nothing more is done; read the volume with plan-a-failed-replica-rebuild or read-volume-replica-history"
        fi
        if [ "$(j .rep_gone start)" = true ] && [ "$(j '.new | length' start)" -ge 1 ]; then
            echo "$ME: Longhorn is rebuilding $VOL: $REP is gone and $(j '[.new[] | "\(.name) on \(.node) (mode \(.mode))"] | join(", ")' start) is listed — reading back for up to ${READBACK_S}s"
            break
        fi
        why="$REP $(if [ "$(j .rep_gone start)" = true ]; then echo gone; else echo "still listed"; fi), new replicas: $(none '[.new[] | .name]' start); replicas now $(none .names start)"
    else
        why="$(cat "$WORK/start.why")"
    fi
    elapsed=$(($(date -u +%s) - start))
    if [ "$elapsed" -ge "$START_S" ]; then
        fail "$REP was deleted, but the rebuild did NOT start in ${elapsed}s: $why. spec.numberOfReplicas is $N; read the volume with plan-a-failed-replica-rebuild or read-volume-replica-history"
    fi
    sleep "$POLL_S"
done

# --- step 5: read back ----------------------------------------------------------
# Past the bound the answer is one of three (at_the_bound): a rebuild
# still MOVING is in progress, not a failure (backlog 090643a1).
start="$(date -u +%s)"
moved="$start"
last_sig=""
while :; do
    ok=0
    SETTLED=""
    if observe back; then
        ok=1
        sig="$(jq -r .moving "$WORK/back.json")"
        if [ "$sig" != "$last_sig" ]; then
            last_sig="$sig"
            moved="$(date -u +%s)"
        fi
        # The retained copies are held to the plan's placements, but the
        # replacement is new: one listed with no node read as a third
        # distinct node beside two (review run f7c634e8, B1). And the
        # modes judged RW are the engine's, which must be running now
        # (review run 950a5222, B1). Either gap cannot answer, as in the
        # plan.
        if ! gap="$(no_evidence "$WORK/back.json")"; then
            ok=0
            why="the evidence check would not compute over Longhorn's answer"
        elif [ -n "$gap" ]; then
            ok=0
            why="$gap"
        elif [ "$(j .vuid_same back)" = true ] && [ "$(j .rep_gone back)" = true ] \
            && [ "$(j .kept_all back)" = true ] && [ "$(j .kept_same back)" = true ] \
            && [ "$(j '.kept_unwell | length' back)" = 0 ] && [ "$(j '.new | length' back)" = 1 ] \
            && [ "$(j .n back)" = "$N" ] && [ "$(j .spec back)" = "$N" ] \
            && [ "$(j .all_ok back)" = true ] && [ "$(j .rule_same back)" = true ] \
            && [ "$(j .distinct back)" = "$N" ] \
            && [ "$(j .robustness back)" = healthy ]; then
            echo "$ME: $VOL has $N healthy RW replicas on $N $WORD ($(j '.wheres | join(", ")' back)) — $REP is gone, rebuilt as $(j '.new[0].name' back) on $(j '.new[0].node' back) — read back: spec.numberOfReplicas=$N unchanged, robustness healthy (after $(($(date -u +%s) - start))s)"
            exit 0
        else
            why="spec.numberOfReplicas $(j .spec back), robustness $(j .robustness back), replicas $(none .names back); placement rule $(if [ "$(j .rule_same back)" = true ]; then echo "as signed ($WORD)"; else echo "NOT as signed ($WORD)"; fi); retained not RW and healthy: $(none .kept_unwell back); retained gone: $(none .kept_gone back); rebuilding: $(jq -r '.rebuild_progress | if . == [] then "none" else join(", ") end' "$WORK/back.json")"
            SETTLED="$(settled_why "$WORK/back.json")"
        fi
    else
        why="$(cat "$WORK/back.why")"
    fi
    elapsed=$(($(date -u +%s) - start))
    if [ "$elapsed" -ge "$READBACK_S" ]; then
        at_the_bound "$elapsed" "$moved" "$ok" "$why" "The delete stands; read the volume with read-volume-replica-history"
    fi
    sleep "$POLL_S"
done
