#!/usr/bin/env bash
# volume-replicas.sh — raise ONE Longhorn volume's replica count, through
# a rendered plan a passkey signs. The ops verbs
# `plan-a-volume-replica-change` (--plan) and `set-volume-replicas`.
#
#   volume-replicas.sh --plan <volume> <replicas>
#   volume-replicas.sh <volume> <replicas> <plan-sha256>
#
# WHY IT EXISTS (backlog f5f182fc; backlog 52ea56ac, review 60b87bff N2).
# The dev pod's /work volume (PVC boss-dev/boss-dev-work, Longhorn volume
# pvc-dd7b5ac3-…, 40 GiB) was made by the StorageClass
# longhorn-dev-disposable with numberOfReplicas "1", and its one replica
# lives on w-1. w-1 drains on 2026-09-30 for its second NVMe, and under
# Longhorn's default node-drain-policy (block-if-contains-last-replica)
# that last replica holds the drain — the dev session is what gets
# evicted. A StorageClass parameter applies only when a volume is made;
# the live knob is volumes.longhorn.io spec.numberOfReplicas. The dev
# session cannot read or write longhorn.io (Forbidden), and editing
# boss-dev.yaml restarts the session, so the change is a forge verb over
# the ops_kubectl door (the admin kubeconfig David placed,
# infra/estate/ops-credentials.sh). David asked for it 2026-09-30 ~02:50Z.
#
# THE SHAPE is design 17835005's, as reclaim-gcp-root's and
# shutdown-node's: the verb file declares requires_approval and names
# plan-a-volume-replica-change as its plan_verb, so the runner renders
# this script's --plan onto the request's approve step, and hands the
# write sha256 of the SIGNED plan. The write re-renders and patches
# nothing unless today's plan hashes to it.
#
# THE BOUND is this script's, never a parameter beyond the two it checks:
#   * the volume is one name of the shape Longhorn gives a provisioned
#     PV, pvc-<uuid> in lower case, in namespace longhorn-system — a name
#     Longhorn does not hold is a refusal;
#   * the count is 1, 2 or 3 AND greater than spec.numberOfReplicas now.
#     This verb ONLY RAISES, and never deletes a replica. A lowered count
#     is not a door it opens: Longhorn v1.11.3 trims the replicas a
#     lowered count leaves over ONLY when an eviction is requested,
#     best-effort data locality has a local replica, or replica
#     auto-balance is on (controller/volume_controller.go
#     cleanupExtraHealthyReplicas; review 091904d3) — under the defaults
#     they stand, and which one goes otherwise is Longhorn's choice, not
#     the plan's. (This line said Longhorn always deletes them until
#     backlog ab39a34e.) Moving a replica is move-volume-replica's;
#   * at least one replica is healthy — there is something to rebuild
#     from;
#   * enough Longhorn nodes can take a new replica to put every replica on
#     a DISTINCT node. A node can when it allows scheduling, is not being
#     evicted, reads Ready and Schedulable (Longhorn marks a cordoned node
#     unschedulable), holds no live replica of this volume, and has a disk
#     that allows scheduling with room for the volume's size. Room is
#     Longhorn's scheduling ledger — storageMaximum − storageReserved −
#     storageScheduled — read at 100% over-provisioning, so it can only
#     under-count what Longhorn would place: a refusal here is never a
#     change Longhorn would have made.
#   * WHERE is the volume's own placement rule, read with Longhorn's
#     settings through infra/lib/longhorn-ledger.sh's lh_rule (backlog
#     f50996f0): a disk is a place only if its tags carry the volume's
#     diskSelector (and its node the nodeSelector; an untagged volume
#     reaches a tagged disk only where allow-empty-disk-selector-volume
#     says so). When the volume allows two copies on one node
#     (replicaSoftAntiAffinity enabled, or `ignored` with the setting
#     true), "distinct" above means distinct DISKS: the candidates are
#     the admitted disks that hold no live copy, and the read-back counts
#     healthy copies on distinct disks. When it refuses same-node copies
#     — the default — everything above is by node, as it always was.
#     This is the rule set-volume-placement signs; the door that steered a
#     volume onto two disks of one node and the door that raises it agree.
#
# THE PLAN (stdout; sha256 on stderr as `plan-sha256:`, since a hash
# cannot be inside what it hashes) names the volume and its uid (review
# c08384ab: a volume recreated under the name is not the one approved),
# its claim, size,
# state, robustness, the count before and after, the one patch, every
# replica of the volume with its node, disk and health, and every
# Longhorn node's verdict with its reason. No clock and no LIVE free
# space in the bytes: storageAvailable moves every second on a busy disk,
# and a plan that signed it could never be run — it rides stderr. The
# room figure is in whole GiB. The count before is IN the bytes, so a
# second run of an applied plan re-renders to a refusal: at most once.
#
# THE WRITE is one `kubectl patch volumes.longhorn.io --type=json` that
# TESTS spec.numberOfReplicas is still the planned value and replaces it —
# a compare-and-set, so a change made between the render and the patch
# fails the patch rather than being overwritten. Nothing else is written.
# It is bound to what the plan signed (review 6cb8e17b): a read just
# before it must show the plan's volume (the uid the passkey signed,
# review c08384ab), count and placement rule, and the patch tests the
# uid and every spec field the plan signs at the value of the read the
# plan hashed — an absent one as absent, so one gaining a value fails it
# (lh_holds). It does NOT test the resourceVersion: Longhorn's status
# writes on an attached volume move it, and the signed raise of pgdata
# failed 422 on that alone (backlog 4a47b5dd). A refused patch reads the
# volume again and names the signed field that moved, or that none did
# (lh_moved). The rule must be
# the volume's own: one that reads a Longhorn setting (an anti-affinity
# field `ignored`, or an empty selector beside tagged disks or nodes;
# lh_rule_reads) rests on an object no patch of the volume can test, and
# the plan refuses it, naming the setting.
#
# THE EFFECT IS READ BACK. Every BOSS_REPLICAS_POLL_S (default 15) up to
# BOSS_REPLICAS_WAIT_S (default 1500, inside the verb's 1800 s timeout so
# the verdict is this script's, not the runner's kill): the volume's
# spec.numberOfReplicas and robustness, and its replicas. Only when the
# spec reads the new count AND that many replicas report healthy
# (spec.healthyAt set, spec.failedAt empty — Longhorn's own test, the one
# node-status reads) on that many DISTINCT places — nodes, or disks the
# selector admits where the volume allows two copies on one node (WHERE,
# above) — is the line the verb file declares as `effect` printed. Two
# replicas on one node survive nothing a drain does, and a volume counted
# by disk has chosen that; the verb's registry text says so (review
# 208f17f5 B1). A rebuild that outlasts the wait exits 1 saying the volume
# is NOT proven, naming the healthy places, the replicas not yet healthy
# and the failed ones; the patch stands and Longhorn goes on rebuilding.
#
# NO EVIDENCE IS NOT A PASS: a read that could not look is CANNOT ANSWER
# and exit 1, never a plan and never an empty cluster. Exit 78 is a
# refusal (the request was wrong, or is no longer true).
set -uo pipefail

ME=set-volume-replicas
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/lib/sor.sh
. "$HERE/../lib/sor.sh"
# shellcheck source=infra/estate/ops-credentials.sh
. "$HERE/../estate/ops-credentials.sh"
# jq_doc_file: on jq-1.6 `jq -e` passes an input carrying no document
# (backlog d96e38ab), so every guard below asks that first.
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"
# lh_rule / lh_admits / lh_place: the volume's placement rule, one copy
# shared with set-volume-placement and lower-volume-replicas.
# shellcheck source=infra/lib/longhorn-ledger.sh
. "$HERE/../lib/longhorn-ledger.sh"

LH=longhorn-system
VOL_RE='^pvc-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
unread() { fail "CANNOT ANSWER — $* — an unread volume has no plan, and nothing was written"; }

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 2 ] || refuse "usage: volume-replicas.sh --plan <volume> <replicas> — the plan takes the volume and the count and nothing else"
else
    [ $# -eq 3 ] || refuse "usage: volume-replicas.sh <volume> <replicas> <plan-sha256> — this patches only an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-volume-replica-change verb)"
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
VOL="$1"
WANT="$2"
[[ "$VOL" =~ $VOL_RE ]] || refuse "the volume must be one Longhorn volume name, pvc-<uuid> in lower case, got '$VOL'"
[[ "$WANT" =~ ^[1-3]$ ]] || refuse "the replica count must be 1, 2 or 3, got '$WANT'"
command -v jq >/dev/null 2>&1 || fail "jq is not on PATH — Longhorn's answer cannot be read, and no evidence is not a plan"

WAIT_S="${BOSS_REPLICAS_WAIT_S:-1500}"
POLL_S="${BOSS_REPLICAS_POLL_S:-15}"
case "${WAIT_S:-empty}${POLL_S:-empty}" in
    *[!0-9]*) fail "BOSS_REPLICAS_WAIT_S and BOSS_REPLICAS_POLL_S must be whole seconds, got '$WAIT_S' and '$POLL_S'" ;;
esac

WORK="$(mktemp -d)" || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# The kubectl image, present and pinned (a bounded pull, named when it
# fails), before any read.
if ! ready="$(ops_image_ready 2> "$WORK/door.err")"; then
    fail "the kubectl door cannot run: $(tr '\n' ' ' < "$WORK/door.err")"
fi
echo "$ME: kubectl image $ready" >&2
K="$(ops_kubectl)"

# read_volume — the volume into $WORK/vol.json. A volume Longhorn does
# not hold is a refusal; any other failure cannot answer.
read_volume() {
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if ! $K get volumes.longhorn.io "$VOL" -n "$LH" -o json --request-timeout=20s \
            > "$WORK/vol.json" 2> "$WORK/vol.err"; then
        if grep -q NotFound "$WORK/vol.err"; then
            refuse "Longhorn holds no volume $VOL in $LH ($(tr '\n' ' ' < "$WORK/vol.err"))"
        fi
        unread "volumes.longhorn.io $VOL: $(tr '\n' ' ' < "$WORK/vol.err")"
    fi
    [ "$(jq -r '.metadata.name // ""' "$WORK/vol.json" 2>/dev/null)" = "$VOL" ] \
        || unread "volumes.longhorn.io $VOL did not read back as that volume: $(head -c 200 "$WORK/vol.json" | tr '\n' ' ')"
}

# read_list <resource> <file> — a Longhorn list into $WORK/<file>.
read_list() {
    # shellcheck disable=SC2086
    if ! $K get "$1" -n "$LH" -o json --request-timeout=30s > "$WORK/$2" 2> "$WORK/$2.err"; then
        unread "$1: $(tr '\n' ' ' < "$WORK/$2.err")"
    fi
    jq_doc_file "$WORK/$2" && jq -e '.items | type == "array"' "$WORK/$2" >/dev/null 2>&1 \
        || unread "$1 did not read back as a list (its first 200 bytes: '$(head -c 200 "$WORK/$2" | tr '\n' ' ')')"
}

# read_settings — the four settings the volume's placement rule defers
# to, as one object in $WORK/settings.json. Each must read true or false.
PLACEMENT_SETTINGS="allow-empty-disk-selector-volume allow-empty-node-selector-volume replica-soft-anti-affinity replica-disk-soft-anti-affinity"
read_settings() {
    local s
    echo '{}' > "$WORK/settings.json"
    for s in $PLACEMENT_SETTINGS; do
        # shellcheck disable=SC2086
        if ! $K get settings.longhorn.io "$s" -n "$LH" -o json --request-timeout=20s \
                > "$WORK/setting.json" 2> "$WORK/setting.err"; then
            unread "settings.longhorn.io $s: $(tr '\n' ' ' < "$WORK/setting.err")"
        fi
        jq_doc_file "$WORK/setting.json" && jq -e '.value == "true" or .value == "false"' "$WORK/setting.json" >/dev/null 2>&1 \
            || unread "setting $s did not read as true or false (its first 200 bytes: '$(head -c 200 "$WORK/setting.json" | tr '\n' ' ')')"
        jq --arg k "$s" --slurpfile one "$WORK/setting.json" '. + {($k): $one[0].value}' "$WORK/settings.json" > "$WORK/settings.new" \
            && mv "$WORK/settings.new" "$WORK/settings.json" || unread "setting $s could not be recorded"
    done
}

# facts — one JSON object judged from the reads: the volume's own
# fields and placement rule, its replicas, and every Longhorn node's
# verdict (and, for a volume judged by disk, every disk's).
facts() {
    jq -n --arg v "$VOL" \
        --slurpfile vol "$WORK/vol.json" \
        --slurpfile reps "$WORK/replicas.json" \
        --slurpfile nodes "$WORK/lhnodes.json" \
        --slurpfile settings "$WORK/settings.json" "$LONGHORN_LEDGER_JQ"'
        # v1beta2 serves conditions as a list; v1beta1 served a map.
        def conds: (. // []) | if type == "object" then [.[]] else . end;
        def cond($t): [conds[] | select(.type == $t) | .status] | .[0] // "unreported";
        def healthy: (.spec.healthyAt // "") != "" and (.spec.failedAt // "") == "";
        def failed: (.spec.failedAt // "") != "";
        def gib: (. / 1073741824 | floor);
        $vol[0] as $V
        | lh_rule($V; $settings[0]) as $rule
        | if $rule == null then {rule: null} else (
          (($V.spec.size // "") | tostring | tonumber? // null) as $size
        | [$reps[0].items[] | select(.spec.volumeName == $v)] | sort_by(.metadata.name) as $mine
        | ([$mine[] | select(healthy) | .spec.nodeID] | unique) as $hn
        | ([$mine[] | select(failed | not) | .spec.nodeID // empty] | unique) as $occ
        | ([$mine[] | select(failed | not) | .spec.diskID // empty] | unique) as $occ_disks
        # A disk is a place only if the volume'"'"'s rule admits it.
        | def unadmitted($tags; $ntags):
            if ({tags: $tags, node_tags: $ntags} | lh_admits($rule)) then empty
            else "its tags \($tags | unique | tojson) (node \($ntags | unique | tojson)) are not a place for diskSelector \($rule.sel | tojson), nodeSelector \($rule.node_selector | tojson)" end;
          [$nodes[0].items[] | . as $N | .metadata.name as $n
            | ([(if .spec.allowScheduling != true then "spec.allowScheduling is false" else empty end),
                (if .spec.evictionRequested == true then "an eviction is requested" else empty end),
                ((.status.conditions | cond("Ready")) as $r | if $r != "True" then "Ready is \($r)" else empty end),
                ((.status.conditions | cond("Schedulable")) as $s | if $s != "True" then "Schedulable is \($s)" else empty end)]) as $why
            | [(.spec.disks // {}) | to_entries[] | .key as $d | .value as $ds
                | ($N.status.diskStatus // {})[$d] as $st
                | (if $st == null then null
                   else (($st.storageMaximum // 0) - ($ds.storageReserved // 0) - ($st.storageScheduled // 0)) end) as $room
                | {disk: $d, room: $room, available: ($st.storageAvailable // null),
                   uuid: (if $st == null then null else ($st.diskUUID // null) end),
                   why: [unadmitted(($ds.tags // []); ($N.spec.tags // [])),
                         (if $ds.allowScheduling != true then "allowScheduling is false" else empty end),
                         (if $ds.evictionRequested == true then "an eviction is requested" else empty end),
                         (if $st == null then "no diskStatus reported"
                          else (($st.conditions | cond("Schedulable")) as $s | if $s != "True" then "Schedulable is \($s)" else empty end) end),
                         (if $room != null and $size != null and $room < $size
                          then "room \($room | gib) GiB is short of \($size | gib) GiB" else empty end)]}] as $disks
            | ([$disks[] | select(.why == [])] | .[0] // null) as $fit
            | {name: $n,
               verdict: (if ($occ | index($n)) != null then "holds"
                         elif $why != [] then "cannot"
                         elif $fit != null then "can"
                         else "cannot" end),
               line: (if ($occ | index($n)) != null then "node \($n): holds a replica of this volume"
                      elif $why != [] then "node \($n): cannot take a replica — \($why | join("; "))"
                      elif $fit != null then "node \($n): can take a replica — disk \($fit.disk): room \($fit.room | gib) GiB (maximum − reserved − scheduled) for a \($size | gib) GiB replica"
                      elif $disks == [] then "node \($n): cannot take a replica — it reports no disk"
                      else "node \($n): cannot take a replica — \([$disks[] | "disk \(.disk): \(.why | join(", "))"] | join("; "))" end),
               free: [$disks[] | "node \($n) disk \(.disk): storageAvailable \(if .available == null then "unreported" else "\(.available | gib) GiB" end)"],
               # The same disks judged as places of their own, for a
               # volume that allows two copies on one node: the node'"'"'s
               # reasons apply to each of its disks.
               disk_places: [$disks[] | . as $k
                   | {name: "\($n)/\(.disk)", uuid,
                      verdict: (if .uuid != null and ($occ_disks | index($k.uuid)) != null then "holds"
                                elif ($why + .why) != [] then "cannot" else "can" end),
                      line: (if .uuid != null and ($occ_disks | index($k.uuid)) != null
                             then "disk \($n)/\(.disk): holds a replica of this volume"
                             elif ($why + .why) != [] then "disk \($n)/\(.disk): cannot take a replica — \($why + .why | join("; "))"
                             else "disk \($n)/\(.disk): can take a replica — room \(.room | gib) GiB (maximum − reserved − scheduled) for a \($size | gib) GiB replica" end)}]}]
            | sort_by(.name) as $verdicts
        | ([$verdicts[] | .disk_places[]] | sort_by(.name)) as $dplaces
        | ($dplaces | map({key: (.uuid // ""), value: .name}) | from_entries) as $dname
        | ($rule.place == "disk") as $by_disk
        | {rule: $rule,
           reads: lh_rule_reads($V; $rule; lh_disks($nodes[0].items)),
           identity: (["uid"] | map(select(($V.metadata[.] | type) != "string" or ($V.metadata[.] | length) == 0))),
           uid: ($V.metadata.uid // ""),
           place_word: $rule.place_word,
           size: $size,
           current: ($V.spec.numberOfReplicas // null),
           claim: (($V.status.kubernetesStatus // {}) as $k
                   | if ($k.pvcName // "") != "" then "\($k.namespace)/\($k.pvcName)" else "none" end),
           state: (($V.status.state // "unreported") + (if ($V.status.currentNodeID // "") != "" then " on \($V.status.currentNodeID)" else "" end)),
           robustness: ($V.status.robustness // "unreported"),
           locality: ($V.spec.dataLocality // "unreported"),
           healthy_nodes: (if $by_disk
                           then ([$mine[] | select(healthy) | .spec.diskID] | unique | map($dname[.] // "disk \(.)") | sort)
                           else $hn end),
           occupied: (if $by_disk then $occ_disks else $occ end),
           replicas: [$mine[] | "replica \(.metadata.name) on \(.spec.nodeID // "no node") (disk \(.spec.diskID // "none")): \(if failed then "failed" elif healthy then "healthy" else "not yet healthy (rebuilding, or never finished)" end)"],
           candidates: (if $by_disk then [$dplaces[] | select(.verdict == "can") | .name]
                        else [$verdicts[] | select(.verdict == "can") | .name] end),
           heading: (if $by_disk then "longhorn disks (\($dplaces | length))" else "longhorn nodes (\($verdicts | length))" end),
           nodes: (if $by_disk then [$dplaces[] | .line] else [$verdicts[] | .line] end),
           free: [$verdicts[] | .free[]]}) end' 2> "$WORK/facts.err"
}

# render — read Longhorn now, apply the bounds, and write the plan to
# $WORK/plan. Sets CUR (the count before). Nothing in the bytes is a
# clock or live free space.
render() {
    read_volume
    read_list replicas.longhorn.io replicas.json
    read_list nodes.longhorn.io lhnodes.json
    read_settings
    if ! facts > "$WORK/facts.json"; then
        unread "Longhorn's answer would not parse: $(tr '\n' ' ' < "$WORK/facts.err")"
    fi
    [ "$(jq -r '.rule != null' "$WORK/facts.json")" = true ] \
        || unread "the placement settings did not read as true or false: $(jq -c . "$WORK/settings.json")"
    local f="$WORK/facts.json" size healthy nhealthy nocc need ncand word
    # The write is bound to the volume by its uid and the fields the plan
    # signs, and holds the whole placement rule only when the rule is the
    # volume's own (review 6cb8e17b): a rule that reads a Longhorn setting
    # rests on an object the patch cannot test, so there is no plan to sign.
    [ "$(jq '.identity | length' "$f")" -eq 0 ] \
        || refuse "the read of $VOL names no $(jq -r '.identity | map("metadata.\(.)") | join(" or ")' "$f") — the count update is bound to the volume by it, and without it cannot be; nothing is patched"
    [ "$(jq '.reads | length' "$f")" -eq 0 ] \
        || refuse "the placement rule of $VOL reads Longhorn setting(s) a patch of the volume cannot test: $(jq -r '.reads | join("; ")' "$f") — a change to one between this read and the write would move the rule the raise was signed under. Pin the rule on the volume first — set-volume-placement sets its diskSelector and both anti-affinity fields to enabled or disabled (no door sets a nodeSelector yet) — then render this plan again; nothing is patched"
    word="$(jq -r '.place_word' "$f")"
    size="$(jq -r '.size // "none"' "$f")"
    CUR="$(jq -r '.current // "none"' "$f")"
    case "$size" in '' | *[!0-9]*) unread "volume $VOL reports no size (spec.size '$size')" ;; esac
    case "$CUR" in '' | *[!0-9]*) unread "volume $VOL reports no spec.numberOfReplicas ('$CUR')" ;; esac
    healthy="$(jq -r '.healthy_nodes | join(", ")' "$f")"
    nhealthy="$(jq '.healthy_nodes | length' "$f")"
    if [ "$WANT" -le "$CUR" ]; then
        refuse "spec.numberOfReplicas of $VOL is already $CUR, and $WANT would not raise it — this verb only raises and never deletes a replica: what a lowered count leaves over is Longhorn's to trim or keep, by settings this plan does not read (move-volume-replica moves one by name). Replicas now: healthy on ${healthy:-no node}; $(jq -r '.replicas | join("; ")' "$f")"
    fi
    [ "$nhealthy" -gt 0 ] \
        || refuse "$VOL has no healthy replica (spec.healthyAt set, spec.failedAt empty), so there is nothing to rebuild a new one from: $(jq -r '.replicas | join("; ")' "$f")"
    nocc="$(jq '.occupied | length' "$f")"
    ncand="$(jq '.candidates | length' "$f")"
    need=$((WANT - nocc))
    if [ "$need" -gt "$ncand" ]; then
        refuse "$WANT replicas of $VOL on $word need $need more $( [ "$word" = "distinct disks" ] && echo "disk(s)" || echo "node(s)") that can take one, and $ncand can: $(jq -r '.nodes | join("; ")' "$f")"
    fi
    {
        echo "plan: set-volume-replicas"
        echo "volume: $VOL"
        # The volume's uid is in the signed bytes (review c08384ab): one
        # deleted and recreated under this name after the approval is
        # another object, and re-renders to a hash the write refuses. Its
        # resourceVersion is not, and nothing tests it: status churn on the
        # same volume moves it, and would spend the approval here or fail
        # the patch there (backlog 4a47b5dd). The patch tests the signed
        # fields instead.
        echo "volume uid: $(jq -r '.uid' "$f")"
        echo "claim: $(jq -r '.claim' "$f")"
        echo "size: $size bytes ($(jq -r '.size | if . % 1073741824 == 0 then "\(. / 1073741824) GiB" else "~\(. / 1073741824 | floor) GiB" end' "$f"))"
        echo "state: $(jq -r '.state' "$f")"
        echo "robustness: $(jq -r '.robustness' "$f")"
        echo "data locality: $(jq -r '.locality' "$f")"
        echo "numberOfReplicas: $CUR -> $WANT"
        echo "placement: $(jq -r '.rule | "diskSelector \(.sel | tojson), nodeSelector \(.node_selector | tojson), same-node copies \(if .node_soft then "allowed" else "refused" end), same-disk copies \(if .disk_soft then "allowed" else "refused" end) — copies count on \(.place_word)"' "$f")"
        echo "command: kubectl patch volumes.longhorn.io $VOL -n $LH --type=json — test the volume's uid and every spec field this plan signs (numberOfReplicas still $CUR, size, dataLocality, diskSelector, nodeSelector and both anti-affinity fields; an absent one as absent) at the values this plan was read from, a read just before the patch showing the same count and placement rule, then replace numberOfReplicas with $WANT; the one field this writes. Longhorn schedules the new replica(s) and rebuilds them from a healthy one; nothing is deleted."
        echo "read-back: until spec.numberOfReplicas reads $WANT and $WANT replicas report healthy (spec.healthyAt set, spec.failedAt empty) on $WANT $word."
        echo
        echo "== replicas of $VOL ($(jq '.replicas | length' "$f")) =="
        jq -r '.replicas[]' "$f"
        echo
        echo "== $(jq -r '.heading' "$f"): which can take a new replica =="
        jq -r '.nodes[]' "$f"
    } > "$WORK/plan"
}

render
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"
jq -r --arg me "$ME" '.free[] | "\($me): live free space, not signed (Longhorn checks it when it schedules): \(.)"' "$WORK/facts.json" >&2

if [ "$PLAN" -eq 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write --------------------------------------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    refuse "today's plan for $VOL (above) hashes to $HASH, not the approved plan $APPROVED — its uid (a volume recreated under this name), its count, its replicas or the nodes that can take one moved since the plan was signed (or this plan already ran). Nothing was patched; render and approve it again"
fi
cat "$WORK/plan"
echo
echo "$ME: plan $APPROVED still holds — setting spec.numberOfReplicas of $VOL from $CUR to $WANT"

# The count update is bound to the WHOLE volume (review 6cb8e17b; it
# tested only the placement fields the volume had until then, so a field
# it lacked could gain a value unseen). The volume is read once more, just
# before the patch; that read must be the volume the plan read (its uid,
# which is in the signed bytes, so the chain runs from the approval to the
# patch — review c08384ab), at the signed count, under the signed
# placement rule. The patch then tests the uid and every spec field the
# plan signs at the value of the read the plan hashed (lh_holds; an
# absent field as absent), so a change to any of them since, an absent
# one gaining a value included, fails the patch and nothing is written.
# It tests no resourceVersion: a status write moves that, and a raise of
# a serving volume failed on it with nothing signed changed (backlog
# 4a47b5dd). The rule reads no Longhorn setting (the plan refuses one
# that does, lh_rule_reads), so the volume is all of it; the read-back
# reads the rule again.
SIGNED='["numberOfReplicas", "size", "dataLocality", "diskSelector", "nodeSelector", "replicaSoftAntiAffinity", "replicaDiskSoftAntiAffinity"]'
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K get volumes.longhorn.io "$VOL" -n "$LH" -o json --request-timeout=20s \
        > "$WORK/guard.json" 2> "$WORK/guard.err" || ! jq_doc_file "$WORK/guard.json"; then
    fail "$VOL could not be read again before the patch ($(tr '\n' ' ' < "$WORK/guard.err" | cut -c1-200)) — nothing was patched"
fi
if ! GUARD="$(jq -r -n --slurpfile now "$WORK/guard.json" --slurpfile was "$WORK/vol.json" \
        --slurpfile s "$WORK/settings.json" --slurpfile f "$WORK/facts.json" "$LONGHORN_LEDGER_JQ"'
        $now[0] as $N | $was[0] as $W
        | if ($N.metadata.uid | type) != "string" or ($N.metadata.uid | length) == 0
          then "no metadata.uid to bind the patch to"
          elif $N.metadata.name != $W.metadata.name or $N.metadata.uid != $W.metadata.uid
          then "it is not the volume the plan read (uid \($W.metadata.uid), now \($N.metadata.uid))"
          elif $N.spec.numberOfReplicas != $W.spec.numberOfReplicas
          then "spec.numberOfReplicas reads \($N.spec.numberOfReplicas), not the signed \($W.spec.numberOfReplicas)"
          elif lh_rule($N; $s[0]) != $f[0].rule
          then "its placement rule is no longer the one the plan was signed under"
          else "ok" end' 2> "$WORK/guard.err")" || [ "$GUARD" != ok ]; then
    refuse "$VOL read again just before the patch: ${GUARD:-unjudged: $(tr '\n' ' ' < "$WORK/guard.err" | cut -c1-200)} — nothing was patched; render and approve the plan again"
fi
# vol.json is the read the plan above hashed to the approval, so its
# numberOfReplicas is $CUR and its fields are the signed ones.
PATCH="$(jq -c -n --argjson want "$WANT" --argjson signed "$SIGNED" --slurpfile was "$WORK/vol.json" "$LONGHORN_LEDGER_JQ"'
    lh_holds($was[0]; $signed) + [{op: "replace", path: "/spec/numberOfReplicas", value: $want}]' 2> "$WORK/patch.err")" \
    || fail "the patch could not be written from the read of $VOL: $(tr '\n' ' ' < "$WORK/patch.err") — nothing was patched"
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K patch volumes.longhorn.io "$VOL" -n "$LH" --type=json -p "$PATCH" --request-timeout=20s \
        > "$WORK/patch.out" 2> "$WORK/patch.err"; then
    sed 's/^/    /' "$WORK/patch.err" >&2
    # Name the cause (backlog 4a47b5dd): kubectl prints a refused test op
    # as a bare "The request is invalid", so read the volume once more and
    # say which signed field moved since the plan read, or that none did.
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if $K get volumes.longhorn.io "$VOL" -n "$LH" -o json --request-timeout=20s \
            > "$WORK/after.json" 2> "$WORK/after.err" && jq_doc_file "$WORK/after.json" \
        && moved="$(jq -r -n --slurpfile was "$WORK/vol.json" --slurpfile now "$WORK/after.json" \
            --argjson signed "$SIGNED" "$LONGHORN_LEDGER_JQ"'lh_moved($was[0]; $now[0]; $signed)' 2>> "$WORK/after.err")"; then
        echo "$ME: read again after the failed patch: $moved; spec.numberOfReplicas reads $(jq -r '.spec.numberOfReplicas // "unreported"' "$WORK/after.json")" >&2
    else
        echo "$ME: read again after the failed patch: unread ($(tr '\n' ' ' < "$WORK/after.err" | cut -c1-200))" >&2
    fi
    fail "kubectl patch volumes.longhorn.io $VOL did not succeed (its words above) — this run cannot say the count changed; read the volume again with plan-a-volume-replica-change before anything else"
fi
sed 's/^/    /' "$WORK/patch.out"
WORD="$(jq -r '.place_word' "$WORK/facts.json")"
echo "$ME: Longhorn accepted spec.numberOfReplicas=$WANT for $VOL — reading it back (up to ${WAIT_S}s: the spec, and $WANT healthy replicas on $WANT $WORD)"
# A healthy copy's place, as the signed rule counts it: its node, or —
# for a volume that allows two copies on one node — its disk, named
# <node>/<disk> from the nodes read at render.
if [ "$(jq -r '.rule.place' "$WORK/facts.json")" = disk ]; then
    PLACE_JQ='(.spec.diskID // "") as $u | ($dname[0][$u] // "disk \($u)")'
else
    PLACE_JQ='.spec.nodeID'
fi
jq '[.items[] | .metadata.name as $n | (.status.diskStatus // {}) | to_entries[]
     | select((.value.diskUUID // "") != "") | {key: .value.diskUUID, value: "\($n)/\(.key)"}] | from_entries' \
    "$WORK/lhnodes.json" > "$WORK/dname.json" \
    || fail "Longhorn accepted spec.numberOfReplicas=$WANT for $VOL, and the disks read at render could not be named, so nothing is read back and the effect is NOT proven. The patch stands and Longhorn goes on rebuilding — read it again with plan-a-volume-replica-change, whose refusal names the replicas (review 208f17f5 N3)"

# --- the read-back ------------------------------------------------------------
# replicas_of <jq filter on one replica> — the matching replicas of $VOL
# in $WORK/reps.json, each `<name> on <node>`, sorted, or `none`.
replicas_of() {
    jq -r --arg v "$VOL" "[.items[] | select(.spec.volumeName == \$v) | select($1) | \"\\(.metadata.name) on \\(.spec.nodeID // \"no node yet\")\"] | sort | if . == [] then \"none\" else join(\", \") end" "$WORK/reps.json"
}
# live_rule — the placement rule of $VOL now, from the volume just read
# back and its four settings read again, against the rule the plan was
# signed with (review c5c5ffd2): the places counted below are the signed
# rule's, so they prove the raise only while the volume still has it.
# Sets rule_now to `as signed`, or to what it is instead.
live_rule() {
    local s
    echo '{}' > "$WORK/back-settings.json"
    for s in $PLACEMENT_SETTINGS; do
        # shellcheck disable=SC2086
        if ! $K get settings.longhorn.io "$s" -n "$LH" -o json --request-timeout=20s \
                > "$WORK/back-setting.json" 2> "$WORK/back-setting.err" \
            || ! jq_doc_file "$WORK/back-setting.json" \
            || ! jq --arg k "$s" --slurpfile one "$WORK/back-setting.json" '. + {($k): $one[0].value}' \
                "$WORK/back-settings.json" > "$WORK/back-settings.new" 2>> "$WORK/back-setting.err"; then
            rule_now="unread: setting $s: $(tr '\n' ' ' < "$WORK/back-setting.err" | cut -c1-200)"
            return 1
        fi
        mv "$WORK/back-settings.new" "$WORK/back-settings.json"
    done
    rule_now="$(jq -r -n --slurpfile V "$WORK/back.json" --slurpfile s "$WORK/back-settings.json" \
        --slurpfile f "$WORK/facts.json" "$LONGHORN_LEDGER_JQ"'
        lh_rule($V[0]; $s[0]) as $live
        | if $live != null and $live == $f[0].rule then "as signed"
          elif $live == null then "MOVED: a placement setting does not read as true or false"
          else "MOVED: copies now count on \($live.place_word), same-node copies \(if $live.node_soft then "allowed" else "refused" end), diskSelector \($live.sel | tojson)" end' \
        2> "$WORK/back-rule.err")" || rule_now="unread: $(tr '\n' ' ' < "$WORK/back-rule.err" | cut -c1-200)"
    [ "$rule_now" = "as signed" ]
}
HEALTHY='(.spec.healthyAt // "") != "" and (.spec.failedAt // "") == ""'
start="$(date -u +%s)"
rule_now="not read yet"
spec="not read yet"
rob="not read yet"
healthy=""
nhealthy=0
pending="not read yet"
failed="not read yet"
while :; do
    # shellcheck disable=SC2086
    if $K get volumes.longhorn.io "$VOL" -n "$LH" -o json --request-timeout=20s > "$WORK/back.json" 2> "$WORK/back.err" \
        && jq_doc_file "$WORK/back.json"; then
        spec="$(jq -r '.spec.numberOfReplicas // "unreported"' "$WORK/back.json")"
        rob="$(jq -r '.status.robustness // "unreported"' "$WORK/back.json")"
        live_rule || true
    else
        spec="unread: $(tr '\n' ' ' < "$WORK/back.err" | cut -c1-200)"
        rob="unread"
        rule_now="unread with the volume"
    fi
    # shellcheck disable=SC2086
    if $K get replicas.longhorn.io -n "$LH" -o json --request-timeout=30s > "$WORK/reps.json" 2> "$WORK/reps.err" \
        && jq_doc_file "$WORK/reps.json" && jq -e '.items | type == "array"' "$WORK/reps.json" > /dev/null 2>&1; then
        healthy="$(jq -r --arg v "$VOL" --slurpfile dname "$WORK/dname.json" "[.items[] | select(.spec.volumeName == \$v) | select($HEALTHY) | $PLACE_JQ] | unique | join(\", \")" "$WORK/reps.json")"
        nhealthy="$(jq --arg v "$VOL" --slurpfile dname "$WORK/dname.json" "[.items[] | select(.spec.volumeName == \$v) | select($HEALTHY) | $PLACE_JQ] | unique | length" "$WORK/reps.json")"
        pending="$(replicas_of '(.spec.healthyAt // "") == "" and (.spec.failedAt // "") == ""')"
        failed="$(replicas_of '(.spec.failedAt // "") != ""')"
    else
        healthy=""
        nhealthy=0
        pending="unread: $(tr '\n' ' ' < "$WORK/reps.err" | cut -c1-200)"
        failed="unread"
    fi
    elapsed=$(($(date -u +%s) - start))
    if [ "$spec" = "$WANT" ] && [ "$nhealthy" -ge "$WANT" ] && [ "$rule_now" = "as signed" ]; then
        echo "$ME: $VOL has $nhealthy healthy replicas on $nhealthy $WORD ($healthy) — read back: spec.numberOfReplicas=$spec, robustness $rob (after ${elapsed}s)"
        exit 0
    fi
    if [ "$elapsed" -ge "$WAIT_S" ]; then
        fail "Longhorn accepted spec.numberOfReplicas=$WANT for $VOL, and after ${elapsed}s it is NOT proven: spec.numberOfReplicas=$spec, robustness $rob, placement rule $rule_now, healthy on $nhealthy of the $WORD (${healthy:-none}); not yet healthy: $pending; failed: $failed. The patch stands and Longhorn goes on rebuilding — read it again with plan-a-volume-replica-change, whose refusal names the replicas"
    fi
    sleep "$POLL_S"
done
