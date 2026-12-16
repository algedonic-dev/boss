#!/usr/bin/env bash
# A signed change of ONE Longhorn volume's placement rule (backlog
# e24e0dfb): its spec.diskSelector (the disk tags a replica's disk must
# hold), spec.replicaSoftAntiAffinity (may two replicas share a node) and
# spec.replicaDiskSoftAntiAffinity (may two replicas share a disk).
#
#   volume-placement.sh --plan <volume> <selector> <node-aa> <disk-aa>
#   volume-placement.sh <volume> <selector> <node-aa> <disk-aa> <plan-sha256>
#
# <selector> is `none` (no tags) or a comma list of disk tags from the
# disk-tag door's vocabulary (durable, postgres, scratch); <node-aa> and
# <disk-aa> are Longhorn's enabled | disabled | ignored (ignored defers to
# the replica-soft-anti-affinity / replica-disk-soft-anti-affinity
# setting).
#
# WHY: Longhorn places a replica by disk TAG, never by disk name, and no
# volume in the estate carried a selector, so nothing steered the system
# of record's database off a build node's disk (2026-12-04: its copies on
# w-4 and on w-1's u-scratch; plan-a-volume-replica-move 6066eeab refused
# because Longhorn could pick a disk without growth headroom). David's
# plan A (decision_20261204 on e24e0dfb) gives every durable volume
# [durable] with same-node copies allowed, so both copies live on w-3's
# two Micron drives.
#
# THIS MOVES NOTHING. A replica on a disk the new rule does not admit
# stays where it is until a replica verb retires it; Longhorn only stops
# placing NEW replicas there. The plan names each such replica.
#
# The plan refuses a rule under which a rebuild could be stranded: fewer
# places than spec.numberOfReplicas, counted as distinct nodes while
# same-node copies are refused, else distinct disks while same-disk
# copies are refused, else any one admitted disk, and never more than the
# distinct zones while same-zone copies are refused. A disk counts only
# when it passes every condition Longhorn's replica scheduler checks
# BEFORE space, as read (infra/lib/longhorn-ledger.sh lh_disks, the one
# copy the replica verbs share): the node allows scheduling, has no
# eviction requested and reports Ready and Schedulable True; the disk
# allows scheduling, has no eviction requested, is registered (a
# diskStatus with a UUID) and reports Schedulable True; and its type
# serves the volume's data engine (filesystem for v1, block for v2), as
# move-volume-replica.sh judges it. Anything unreported does not count. A
# volume with no node selector does not count a tagged node's disks unless
# allow-empty-node-selector-volume is true. A volume with a backing image
# is refused: the image's own disk constraints are not judged here.
#
# NOT JUDGED: space. Longhorn checks free space and size when it places a
# replica, and the replica verbs judge growth headroom when one moves.
# The plan says so in its signed bytes; the free space it shows moves
# while a person reads, so it is printed on stderr and never signed.
#
# THE PLAN IS STDOUT, BYTE FOR BYTE, and its `plan-sha256:` line rides
# stderr: the ops runner hashes every byte of stdout and refuses a plan
# whose declared hash differs (infra/ops/ops-runner.sh render), so
# nothing unsigned may share stdout with it.
#
# Signed: the volume's identity (uid), replica count, node selector and
# data engine, its three current values, the requested three, the zone
# rule, its replicas (name, node, disk), the admitted disks (node, name,
# uuid, type, tags, zone) and each disk the rule's tags admit but the
# scheduler would skip, with why. A change to any of them makes the
# approved plan stale.
# The patch is one compare-and-set on what the plan signed: it tests the
# uid and every spec field the plan signs as the plan read it — replica
# count, node selector, zone rule, dataEngine, backingImage and the three
# current values, an absent one as absent, so one gaining a value refuses
# it (lh_holds). It tests no resourceVersion: a status write on a serving
# volume moves that, and the signed raise of pgdata failed on it with
# nothing signed changed (backlog 4a47b5dd). A refused patch names the
# signed field that moved, or that none did (lh_moved). The node, replica
# and setting reads are separate objects and not one transaction with it.
#
# After the patch is sent, a failure names what was observed, never more:
#   * REFUSED by the server (kubectl printed a definite rejection: invalid,
#     conflict, forbidden, not found, bad request) and the volume reads its
#     old rule: this approval did not change it.
#   * Outcome UNKNOWN: no definite answer (a dropped connection, a timeout,
#     a server error that may still be processing), whatever the read
#     shows now, because a request without an answer can still apply; or
#     any failure after which the volume reads the approved rule, neither
#     rule, or cannot be read.
#   * ACKNOWLEDGED but NOT proven: the server accepted the patch, and for
#     the read-back wait the volume could not be read or read another rule.
# The uncertain two say to inspect the live rule (render
# plan-a-volume-placement) before any fresh approval. A signal or process death after the send can leave the rule
# applied; the runner's single-use claim refuses a silent replay, and a
# reversal is a freshly rendered and approved inverse.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/lib/sor.sh
. "$HERE/../lib/sor.sh"
# shellcheck source=infra/estate/ops-credentials.sh
. "$HERE/../estate/ops-credentials.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"
# shellcheck source=infra/lib/longhorn-ledger.sh
. "$HERE/../lib/longhorn-ledger.sh"
LH=longhorn-system
ME=set-volume-placement
refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
# SENT: "" before the patch is sent; "failed" when it failed and the
# outcome is being read; "acknowledged" when the server accepted it.
SENT=
INSPECT='inspect the live rule by rendering plan-a-volume-placement before any fresh approval'
unread() {
    case "$SENT" in
    failed) fail "the patch's outcome is UNKNOWN — it failed and then $*; $INSPECT";;
    acknowledged) fail "the patch was ACKNOWLEDGED but its read-back is NOT proven — $*; $INSPECT";;
    esac
    fail "CANNOT ANSWER — $*; no evidence is not a pass"
}
MODE=write
if [ "${1-}" = --plan ]; then
    MODE=plan
    ME=plan-a-volume-placement
    shift
    [ $# -eq 4 ] || refuse 'usage: volume-placement.sh --plan <volume> <selector|none> <node-aa> <disk-aa>'
else
    [ $# -eq 5 ] || refuse 'usage: volume-placement.sh <volume> <selector|none> <node-aa> <disk-aa> <plan-sha256> — this applies only an APPROVED plan'
    [[ "$5" =~ ^[0-9a-f]{64}$ ]] || refuse 'the approved plan hash must be 64 lowercase hex characters'
    APPROVED="$5"
fi
VOL="$1"
SEL_ARG="$2"
NODE_AA="$3"
DISK_AA="$4"
[[ "$VOL" =~ ^pvc-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] \
    || refuse "the volume must be one pvc-<uuid> Longhorn volume, got '$VOL'"
for aa in "$NODE_AA" "$DISK_AA"; do
    case "$aa" in enabled|disabled|ignored) ;; *) refuse "an anti-affinity value is enabled, disabled or ignored, got '$aa'";; esac
done
# The selector: `none`, or tags from the disk-tag door's vocabulary, each
# once, in sorted order, so one rule has one spelling and one hash.
if [ "$SEL_ARG" = none ]; then
    WANT_SEL='[]'
else
    [[ "$SEL_ARG" =~ ^[a-z]+(,[a-z]+)*$ ]] || refuse "the selector is none or a comma list of tags, got '$SEL_ARG'"
    IFS=, read -ra TAGS <<< "$SEL_ARG"
    for t in "${TAGS[@]}"; do
        case "$t" in durable|postgres|scratch) ;; *) refuse "'$t' is not a disk tag the disk-tag door gives (durable, postgres, scratch)";; esac
    done
    sorted="$(printf '%s\n' "${TAGS[@]}" | sort -u | paste -sd, -)"
    [ "$sorted" = "$SEL_ARG" ] || refuse "spell the selector sorted and without repeats: $sorted"
    WANT_SEL="$(printf '%s' "$SEL_ARG" | jq -Rc 'split(",")')"
fi
command -v jq >/dev/null 2>&1 || fail 'jq is not on PATH'
WAIT_S="${BOSS_VOLUME_PLACEMENT_WAIT_S:-60}"
case "${WAIT_S:-empty}" in *[!0-9]*) fail 'BOSS_VOLUME_PLACEMENT_WAIT_S must be whole seconds';; esac
[ "$WAIT_S" -le 60 ] || fail 'the read-back wait is bounded to 60 seconds'
WORK="$(mktemp -d)" || fail 'cannot make a scratch directory'
trap 'rm -rf "$WORK"' EXIT
if ! ready="$(ops_image_ready 2> "$WORK/door.err")"; then
    unread "the kubectl image door: $(cat "$WORK/door.err")"
fi
echo "$ME: kubectl image $ready" >&2
K="$(ops_kubectl)"
get() {
    local file="$1"
    shift
    # shellcheck disable=SC2086 # The published door prints argv for word splitting.
    if ! $K get "$@" --request-timeout=20s > "$WORK/$file" 2> "$WORK/$file.err"; then
        unread "$*: $(cat "$WORK/$file.err")"
    fi
    jq_doc_file "$WORK/$file" || unread "$* returned no single JSON document"
}
read_volume() {
    get volume.json volumes.longhorn.io "$VOL" -n "$LH" -o json
    jq_doc_file "$WORK/volume.json" && jq -e --arg v "$VOL" '.metadata.name == $v and (.metadata.uid | type == "string" and length > 0)
        and (.metadata.resourceVersion | type == "string" and length > 0)
        and (.spec.numberOfReplicas | type == "number" and . > 0)
        and ((.spec.replicaZoneSoftAntiAffinity // "ignored") | IN("enabled", "disabled", "ignored"))
        and ((.spec.dataEngine // "v1") | IN("v1", "v2"))
        and ((.spec.backingImage // "") | type == "string")
        and ((.spec.diskSelector // []) | type == "array" and all(type == "string"))
        and ((.spec.nodeSelector // []) | type == "array" and all(type == "string"))
        and ((.spec.replicaSoftAntiAffinity // "ignored") | IN("enabled", "disabled", "ignored"))
        and ((.spec.replicaDiskSoftAntiAffinity // "ignored") | IN("enabled", "disabled", "ignored"))' "$WORK/volume.json" >/dev/null \
        || unread "volume $VOL did not read as one Longhorn volume with a replica count, a v1 or v2 data engine and readable placement fields"
}
read_volume
get replicas.json replicas.longhorn.io -n "$LH" -l "longhornvolume=$VOL" -o json
jq_doc_file "$WORK/replicas.json" && jq -e '.items | type == "array" and all((.metadata.name | type == "string") and (.spec.nodeID | type == "string") and (.spec.diskID | type == "string"))' "$WORK/replicas.json" >/dev/null \
    || unread "the replicas of $VOL did not read with a node and a disk each"
get nodes.json nodes.longhorn.io -n "$LH" -o json
jq_doc_file "$WORK/nodes.json" && jq -e '.items | type == "array" and length > 0 and all(
    (.metadata.name | type == "string" and length > 0)
    and (.spec.disks | type == "object")
    and ((.status.diskStatus // {}) | type == "object"))' "$WORK/nodes.json" >/dev/null \
    || unread 'Longhorn nodes did not return a disk inventory'
for s in allow-empty-disk-selector-volume allow-empty-node-selector-volume \
    replica-soft-anti-affinity replica-disk-soft-anti-affinity replica-zone-soft-anti-affinity; do
    get "setting-$s.json" settings.longhorn.io "$s" -n "$LH" -o json
    jq_doc_file "$WORK/setting-$s.json" && jq -e '.value == "true" or .value == "false"' "$WORK/setting-$s.json" >/dev/null \
        || unread "setting $s did not read as true or false"
done
setting() { jq -r .value "$WORK/setting-$1.json"; }

# Everything the plan reasons over, in one document.
jq -n --slurpfile v "$WORK/volume.json" --slurpfile r "$WORK/replicas.json" --slurpfile n "$WORK/nodes.json" \
    --argjson want_sel "$WANT_SEL" --arg want_node "$NODE_AA" --arg want_disk "$DISK_AA" \
    --arg allow_empty "$(setting allow-empty-disk-selector-volume)" \
    --arg allow_empty_node "$(setting allow-empty-node-selector-volume)" \
    --arg node_soft_setting "$(setting replica-soft-anti-affinity)" \
    --arg disk_soft_setting "$(setting replica-disk-soft-anti-affinity)" \
    --arg zone_soft_setting "$(setting replica-zone-soft-anti-affinity)" "$LONGHORN_LEDGER_JQ"'
    # The scheduler'"'"'s conditions before space, from the one shared copy
    # (lh_disks: the node'"'"'s and the disk'"'"'s reasons, unreported is not
    # True), plus a UUID and the engine'"'"'s disk type, as
    # move-volume-replica.sh judges them.
    $v[0] as $V
    | ($V.spec.replicaZoneSoftAntiAffinity // "ignored") as $zone_rule
    | ($V.spec.dataEngine // "v1") as $engine
    | ($n[0].items | map({key: .metadata.name, value: (.status.zone // "")}) | from_entries) as $zones
    | [lh_disks($n[0].items)[] as $d
        | {node: $d.node, name: $d.name, uuid: $d.uuid, type: $d.type,
           tags: ($d.tags | unique), node_tags: $d.node_tags, zone: ($zones[$d.node] // ""),
           why: ($d.node_why + $d.why
                 + (if ($d.uuid // "") == "" then ["reports no diskUUID"] else [] end)
                 + (if ($engine == "v2" and $d.type != "block") or ($engine != "v2" and $d.type != "filesystem")
                    then ["disk type \($d.type) does not serve a \($engine) volume"] else [] end))}
        | .schedulable = (.why == [])] as $disks
    | {uid: $V.metadata.uid, rv: $V.metadata.resourceVersion, count: $V.spec.numberOfReplicas,
       engine: $engine, backing_image: ($V.spec.backingImage // ""),
       node_selector: ($V.spec.nodeSelector // []), node_selector_key: ($V.spec | has("nodeSelector")),
       zone_rule: $zone_rule,
       zone_soft: (if $zone_rule == "ignored" then $zone_soft_setting == "true" else $zone_rule == "enabled" end),
       cur: {sel: (($V.spec.diskSelector // []) | unique), sel_raw: ($V.spec.diskSelector // []), sel_key: ($V.spec | has("diskSelector")),
             node: ($V.spec.replicaSoftAntiAffinity // "ignored"), node_key: ($V.spec | has("replicaSoftAntiAffinity")),
             disk: ($V.spec.replicaDiskSoftAntiAffinity // "ignored"), disk_key: ($V.spec | has("replicaDiskSoftAntiAffinity"))},
       want: {sel: $want_sel, node: $want_node, disk: $want_disk},
       node_soft: (if $want_node == "ignored" then $node_soft_setting == "true" else $want_node == "enabled" end),
       disk_soft: (if $want_disk == "ignored" then $disk_soft_setting == "true" else $want_disk == "enabled" end),
       disks: $disks}
    | . as $P
    # The wanted rule, judged by the one shared lh_admits (longhorn-ledger.sh)
    # the replica doors read too (backlog f50996f0).
    | {sel: $P.want.sel, node_selector: $P.node_selector,
       allow_empty: ($allow_empty == "true"), allow_empty_node: ($allow_empty_node == "true")} as $want_rule
    | def admits($d): $d | lh_admits($want_rule);
      .admitted = ([$disks[] | select(.schedulable and admits(.)) | {node, name, uuid, type, tags, zone}] | sort_by(.node, .name))
    | .skipped = ([$disks[] | select((.schedulable | not) and admits(.)) | {node, name, why}] | sort_by(.node, .name))
    | .replicas = ([$r[0].items[] | .spec.diskID as $u
        | ([$disks[] | select(.uuid == $u)] | first) as $d
        # One reading with the disk lists: admitted means the rule'"'"'s tags
        # AND the scheduler'"'"'s conditions, as .admitted is built; a disk the
        # tags match but the scheduler would skip says so, with its reason.
        | {name: .metadata.name, node: .spec.nodeID, disk: ($d.name // $u),
           admitted: ($d != null and $d.schedulable and admits($d)),
           skipped: ($d != null and ($d.schedulable | not) and admits($d)),
           why: ($d.why // [])}] | sort_by(.name))
    | .places = (if .node_soft | not then ([.admitted[].node] | unique | length)
                 elif .disk_soft | not then (.admitted | length)
                 else (if (.admitted | length) > 0 then .count else 0 end) end)
    | .place_word = (if .node_soft | not then "distinct nodes" elif .disk_soft | not then "distinct disks" else "any admitted disk" end)
    | ([.admitted[].zone] | unique | length) as $zones
    | if (.zone_soft | not) and $zones < .places
      then .places = $zones | .place_word = "distinct zones" else . end
    ' > "$WORK/facts.json" || unread 'the volume, replicas and disks could not be put together'
q() { jq -r "$1" "$WORK/facts.json"; }

[ "$(q '.cur.sel == .want.sel and .cur.node == .want.node and .cur.disk == .want.disk')" = false ] \
    || refuse "$VOL already reads diskSelector $(q '.want.sel | tojson'), replicaSoftAntiAffinity $NODE_AA, replicaDiskSoftAntiAffinity $DISK_AA; an applied plan cannot run twice"
[ "$(q .backing_image)" = "" ] \
    || refuse "$VOL is built on backing image $(q .backing_image); Longhorn also places a replica by that image's own disk constraints, which this door does not judge, so it cannot say which disks are places"
[ "$(q '.places >= .count')" = true ] \
    || refuse "under diskSelector $(q '.want.sel | tojson') with same-node copies $( [ "$(q .node_soft)" = true ] && echo allowed || echo refused) and same-disk copies $( [ "$(q .disk_soft)" = true ] && echo allowed || echo refused), Longhorn has $(q .places) place(s) ($(q .place_word)) for $(q .count) replicas of $VOL, so a rebuild would be stranded; admitted: $(q '[.admitted[] | "\(.node)/\(.name)"] | join(", ") | if . == "" then "none" else . end'); skipped: $(q '[.skipped[] | "\(.node)/\(.name) (\(.why | join("; ")))"] | join(", ") | if . == "" then "none" else . end')"

{
    echo 'plan: set-volume-placement'
    echo "volume: $VOL (uid $(q .uid)), $(q .count) replicas, nodeSelector $(q '.node_selector | tojson'), dataEngine $(q .engine)"
    echo "replicaZoneSoftAntiAffinity: $(q .zone_rule) (same-zone copies $( [ "$(q .zone_soft)" = true ] && echo allowed || echo refused))"
    echo "diskSelector: $(q '.cur.sel | tojson') -> $(q '.want.sel | tojson')"
    echo "replicaSoftAntiAffinity: $(q .cur.node) -> $NODE_AA (same-node copies $( [ "$(q .node_soft)" = true ] && echo allowed || echo refused))"
    echo "replicaDiskSoftAntiAffinity: $(q .cur.disk) -> $DISK_AA (same-disk copies $( [ "$(q .disk_soft)" = true ] && echo allowed || echo refused))"
    echo "places: $(q .places) ($(q .place_word)) for $(q .count) replicas"
    echo '== replicas (signed) =='
    jq -r '.replicas[] | "\(.name) on \(.node) disk \(.disk): \(if .admitted then "admitted"
        elif .skipped then "NOT admitted — the rule'"'"'s tags match but the scheduler would skip this disk (\(.why | join("; "))); the replica stays, and Longhorn rebuilds none here while that holds"
        else "NOT admitted — stays until a replica verb retires it; never rebuilt there" end)"' "$WORK/facts.json"
    echo '== disks the new rule admits (signed) =='
    jq -r '.admitted[] | "\(.node)/\(.name) uuid \(.uuid) type \(.type) tags \(.tags | tojson) zone \(if .zone == "" then "unlabelled" else .zone end)"' "$WORK/facts.json"
    echo '== disks the rule'"'"'s tags admit but the scheduler would skip (signed) =='
    jq -r 'if .skipped == [] then "none" else .skipped[] | "\(.node)/\(.name): \(.why | join("; "))" end' "$WORK/facts.json"
    echo 'not judged: free space and size. Longhorn checks them when it places a replica; the replica verbs judge growth headroom when one moves.'
    echo 'effect:Longhorn places every NEW replica of this volume only on an admitted disk. No replica is moved, detached or deleted.'
    echo "command: one JSON patch of volumes.longhorn.io/$VOL, testing its uid and every spec field this plan signs as read at apply time (replica count, node selector, zone rule, dataEngine, backingImage and the three current values; an absent one as absent), and setting the three requested."
    echo "inverse: render and approve a fresh plan for $(q '.cur.sel | if . == [] then "none" else join(",") end') $(q .cur.node) $(q .cur.disk)."
} > "$WORK/plan"
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"
# Free space moves while a human reads: printed on STDERR, never signed.
# The runner hashes every byte of stdout against the declared hash, so an
# unsigned line there would make every plan unapprovable.
room() {
    echo '== free space (not signed; the replica verbs judge growth) =='
    jq -r --slurpfile n "$WORK/nodes.json" '.admitted[] | . as $a
        | ($n[0].items[] | select(.metadata.name == $a.node) | .status.diskStatus[$a.name]) as $s
        | "\($a.node)/\($a.name): storageAvailable \($s.storageAvailable // "unread"), storageScheduled \($s.storageScheduled // "unread"), storageMaximum \($s.storageMaximum // "unread")"' "$WORK/facts.json"
}
if [ "$MODE" = plan ]; then
    cat "$WORK/plan"
    room >&2
    echo "plan-sha256: $HASH" >&2
    exit 0
fi
[ "$HASH" = "$APPROVED" ] || refuse "today's plan hashes to $HASH, not signed plan $APPROVED; re-render and approve it again; nothing was patched"
cat "$WORK/plan"
# What the plan signed is the precondition: the uid and every signed spec
# field by the value the plan read (an absent one as absent), then the
# three requested. volume.json is still the read the plan above hashed.
SIGNED='["numberOfReplicas", "nodeSelector", "replicaZoneSoftAntiAffinity", "dataEngine", "backingImage", "diskSelector", "replicaSoftAntiAffinity", "replicaDiskSoftAntiAffinity"]'
cp "$WORK/volume.json" "$WORK/signed.json" || unread 'the signed read could not be kept beside the patch'
PATCH="$(jq -c --slurpfile v "$WORK/signed.json" --argjson signed "$SIGNED" "$LONGHORN_LEDGER_JQ"'
    def field($path; $has; $want): [{op: (if $has then "replace" else "add" end), path: $path, value: $want}];
    lh_holds($v[0]; $signed)
    + field("/spec/diskSelector"; .cur.sel_key; .want.sel)
    + field("/spec/replicaSoftAntiAffinity"; .cur.node_key; .want.node)
    + field("/spec/replicaDiskSoftAntiAffinity"; .cur.disk_key; .want.disk)' "$WORK/facts.json")" \
    || unread 'the patch could not be written from the signed read; nothing was patched'
RULE='[((.spec.diskSelector // []) | unique), (.spec.replicaSoftAntiAffinity // "ignored"), (.spec.replicaDiskSoftAntiAffinity // "ignored")]'
WANT_RULE="$(jq -nc --argjson s "$WANT_SEL" --arg n "$NODE_AA" --arg d "$DISK_AA" '[$s, $n, $d]')"
CUR_RULE="$(jq -c '[.cur.sel, .cur.node, .cur.disk]' "$WORK/facts.json")"
# The read-back must be the volume the plan signed, not a namesake.
same_volume() {
    [ "$(jq -r .metadata.uid "$WORK/volume.json")" = "$(q .uid)" ] \
        || unread "$VOL now reads uid $(jq -r .metadata.uid "$WORK/volume.json"), not the signed $(q .uid)"
}
# shellcheck disable=SC2086
if ! $K patch volumes.longhorn.io "$VOL" -n "$LH" --type=json -p "$PATCH" --request-timeout=20s 2> "$WORK/patch.err"; then
    cat "$WORK/patch.err" >&2
    SENT=failed
    # A DEFINITE refusal is one kubectl prints for a server's 4xx answer
    # that rules the request out (422 invalid, as a failed `test` op is,
    # 409 conflict, 403, 404, 400). Anything else (a dropped connection,
    # a client timeout, `Error from server (Timeout)` or a 5xx that "may
    # still be processing the request") is no answer, and a request with
    # no answer can still apply after any read this run makes.
    answer=none
    grep -qE '^(The request is invalid|Error from server \((Invalid|Conflict|Forbidden|NotFound|BadRequest)\))' "$WORK/patch.err" \
        && answer=refused
    read_volume
    same_volume
    jq -r -n --slurpfile was "$WORK/signed.json" --slurpfile now "$WORK/volume.json" --argjson signed "$SIGNED" \
        --arg me "$ME" "$LONGHORN_LEDGER_JQ"'"\($me): read again after the failed patch: " + lh_moved($was[0]; $now[0]; $signed)' >&2 \
        || echo "$ME: read again after the failed patch: which signed field moved could not be judged" >&2
    got="$(jq -c "$RULE" "$WORK/volume.json")"
    seen="at $(date -u +%H:%M:%SZ) $VOL read"
    [ "$answer" = refused ] && [ "$got" = "$CUR_RULE" ] \
        && fail "the server REFUSED the compare-and-set patch (its answer is above), and $seen its old rule $got: this approval did not change it; re-render plan-a-volume-placement before any further action"
    [ "$got" = "$WANT_RULE" ] \
        && unread "$seen the approved rule $got, so this run cannot say whether that is its write or another's"
    [ "$answer" = none ] && [ "$got" = "$CUR_RULE" ] \
        && unread "no definite answer came back (the error is above) and $seen its old rule $got; a request with no answer can still apply"
    unread "$seen $got, which is neither the old rule $CUR_RULE nor the approved one"
fi
SENT=acknowledged
start="$(date -u +%s)"
while :; do
    read_volume
    same_volume
    got="$(jq -c "$RULE" "$WORK/volume.json")"
    if [ "$got" = "$WANT_RULE" ]; then
        echo "$ME: $VOL reads back diskSelector $(jq -c '.spec.diskSelector // []' "$WORK/volume.json"), replicaSoftAntiAffinity $NODE_AA, replicaDiskSoftAntiAffinity $DISK_AA (was $(q '.cur.sel | tojson'), $(q .cur.node), $(q .cur.disk))"
        exit 0
    fi
    elapsed=$(($(date -u +%s) - start))
    [ "$elapsed" -lt "$WAIT_S" ] \
        || unread "for ${elapsed}s after the server accepted it, $VOL read $got, not the approved $WANT_RULE (another writer, or a read that lags)"
    sleep 5
done
