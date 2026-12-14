#!/usr/bin/env bash
# volume-node-selector.sh — set ONE Longhorn volume's spec.nodeSelector,
# through a rendered plan a passkey signs. The ops verbs
# `plan-a-volume-node-selector` (--plan) and `set-volume-node-selector`.
#
#   volume-node-selector.sh --plan <volume> <selector|none>
#   volume-node-selector.sh <volume> <selector|none> <plan-sha256>
#
# WHY IT EXISTS (backlog e4fdfd80, slice 2). Plan A step 4 (a4f981e4,
# decision_20261207T1450Z_david_plan_a_go) raises pgdata (pvc-93e11a6e) to
# three copies and retires w-4's. The raise (packet 7175b086) was refused
# by volume-replicas.sh: the volume has no nodeSelector while w-1, w-2 and
# w-4 carry tags, so its placement reads the global
# allow-empty-node-selector-volume, which a patch of the volume cannot
# test (review 6cb8e17b). On origin/main 3b3c7e09a1 set-volume-placement
# TESTS spec.nodeSelector in its compare-and-set and never sets it, so no
# door could give the volume a rule of its own. This is that door, a verb
# pair of its own so set-volume-placement's signed plans and effect stay
# as they are.
#
# THE BOUND, as set-volume-placement's:
#   * the volume is one pvc-<uuid> Longhorn volume with no backing image;
#   * the selector is `none` or node tags from the node-tag door's
#     vocabulary (tag-longhorn-node.sh: durable, dev-build), each once, in
#     sorted order, so one rule has one spelling and one hash;
#   * it differs from the volume's nodeSelector now (an applied plan
#     cannot run twice);
#   * NO HEALTHY PLACE, NO SELECTOR. The rule it makes (the volume's own
#     diskSelector, the wanted nodeSelector, Longhorn's two empty-selector
#     settings, read) is judged by the shared lh_admits
#     (longhorn-ledger.sh) over every disk the scheduler would use
#     (lh_disks: node and disk Ready, Schedulable, allowed, not evicting,
#     a diskUUID, a type that serves the volume's engine). Places are
#     counted as the volume's anti-affinity spreads them (distinct nodes,
#     distinct disks, or any disk; capped by zones when same-zone copies
#     are refused). Fewer places than numberOfReplicas is REFUSED: a
#     rebuild would be stranded.
#
# THE PLAN (stdout byte for byte; plan-sha256 and the free space ride
# stderr) signs the volume's identity, replica count, diskSelector and
# anti-affinity (kept), its nodeSelector now and after, every replica and
# whether the new rule admits its disk, every disk it admits, and every
# disk the rule's tags admit that the scheduler would skip.
#
# THE WRITE is one JSON patch of the volume: a test of its uid and of
# every spec field the plan signs as the plan read it — replica count,
# diskSelector, nodeSelector, the three anti-affinity values, dataEngine
# and backingImage, an absent one as absent (lh_holds) — then the
# nodeSelector. No resourceVersion test: a status write on a serving
# volume moves it, and the signed raise of the same volume failed on
# that alone (backlog 4a47b5dd). A refused patch names the signed field
# that moved, or that none did (lh_moved). After the patch is sent a
# failure names what was observed: REFUSED (a definite rejection, and the
# old selector reads),
# UNKNOWN (no definite answer, or a read that cannot say), or
# ACKNOWLEDGED but NOT proven (accepted, and for the read-back wait,
# bounded at 60 s, the volume read another selector).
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
ME=set-volume-node-selector
refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
SENT=
INSPECT='inspect the live selector by rendering plan-a-volume-node-selector before any fresh approval'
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
    ME=plan-a-volume-node-selector
    shift
    [ $# -eq 2 ] || refuse 'usage: volume-node-selector.sh --plan <volume> <selector|none>'
else
    [ $# -eq 3 ] || refuse 'usage: volume-node-selector.sh <volume> <selector|none> <plan-sha256> — this applies only an APPROVED plan'
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || refuse 'the approved plan hash must be 64 lowercase hex characters'
    APPROVED="$3"
fi
VOL="$1"
SEL_ARG="$2"
[[ "$VOL" =~ ^pvc-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] \
    || refuse "the volume must be one pvc-<uuid> Longhorn volume, got '$VOL'"
if [ "$SEL_ARG" = none ]; then
    WANT_SEL='[]'
else
    [[ "$SEL_ARG" =~ ^[a-z-]+(,[a-z-]+)*$ ]] || refuse "the selector is none or a comma list of node tags, got '$SEL_ARG'"
    IFS=, read -ra TAGS <<< "$SEL_ARG"
    for t in "${TAGS[@]}"; do
        case "$t" in durable|dev-build) ;; *) refuse "'$t' is not a node tag the node-tag door gives (durable, dev-build)";; esac
    done
    sorted="$(printf '%s\n' "${TAGS[@]}" | sort -u | paste -sd, -)"
    [ "$sorted" = "$SEL_ARG" ] || refuse "spell the selector sorted and without repeats: $sorted"
    WANT_SEL="$(printf '%s' "$SEL_ARG" | jq -Rc 'split(",")')"
fi
command -v jq >/dev/null 2>&1 || fail 'jq is not on PATH'
WAIT_S="${BOSS_VOLUME_NODE_SELECTOR_WAIT_S:-60}"
case "${WAIT_S:-empty}" in *[!0-9]*) fail 'BOSS_VOLUME_NODE_SELECTOR_WAIT_S must be whole seconds';; esac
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

# Everything the plan reasons over, in one document: the volume's own
# placement rule with the wanted nodeSelector in it.
jq -n --slurpfile v "$WORK/volume.json" --slurpfile r "$WORK/replicas.json" --slurpfile n "$WORK/nodes.json" \
    --argjson want_ns "$WANT_SEL" \
    --arg allow_empty "$(setting allow-empty-disk-selector-volume)" \
    --arg allow_empty_node "$(setting allow-empty-node-selector-volume)" \
    --arg node_soft_setting "$(setting replica-soft-anti-affinity)" \
    --arg disk_soft_setting "$(setting replica-disk-soft-anti-affinity)" \
    --arg zone_soft_setting "$(setting replica-zone-soft-anti-affinity)" "$LONGHORN_LEDGER_JQ"'
    $v[0] as $V
    | ($V.spec.replicaZoneSoftAntiAffinity // "ignored") as $zone_rule
    | ($V.spec.dataEngine // "v1") as $engine
    | ($V.spec.replicaSoftAntiAffinity // "ignored") as $node_aa
    | ($V.spec.replicaDiskSoftAntiAffinity // "ignored") as $disk_aa
    | ($n[0].items | map({key: .metadata.name, value: (.status.zone // "")}) | from_entries) as $zones
    | [lh_disks($n[0].items)[] as $d
        | {node: $d.node, name: $d.name, uuid: $d.uuid, type: $d.type,
           tags: ($d.tags | unique), node_tags: ($d.node_tags | unique), zone: ($zones[$d.node] // ""),
           why: ($d.node_why + $d.why
                 + (if ($d.uuid // "") == "" then ["reports no diskUUID"] else [] end)
                 + (if ($engine == "v2" and $d.type != "block") or ($engine != "v2" and $d.type != "filesystem")
                    then ["disk type \($d.type) does not serve a \($engine) volume"] else [] end))}
        | .schedulable = (.why == [])] as $disks
    | {uid: $V.metadata.uid, rv: $V.metadata.resourceVersion, count: $V.spec.numberOfReplicas,
       engine: $engine, backing_image: ($V.spec.backingImage // ""),
       disk_sel: (($V.spec.diskSelector // []) | unique), disk_sel_raw: ($V.spec.diskSelector // []),
       disk_sel_key: ($V.spec | has("diskSelector")),
       node_aa: $node_aa, node_aa_key: ($V.spec | has("replicaSoftAntiAffinity")),
       disk_aa: $disk_aa, disk_aa_key: ($V.spec | has("replicaDiskSoftAntiAffinity")),
       cur_ns: (($V.spec.nodeSelector // []) | unique), cur_ns_raw: ($V.spec.nodeSelector // []),
       cur_ns_key: ($V.spec | has("nodeSelector")),
       want_ns: $want_ns,
       zone_rule: $zone_rule,
       zone_soft: (if $zone_rule == "ignored" then $zone_soft_setting == "true" else $zone_rule == "enabled" end),
       node_soft: (if $node_aa == "ignored" then $node_soft_setting == "true" else $node_aa == "enabled" end),
       disk_soft: (if $disk_aa == "ignored" then $disk_soft_setting == "true" else $disk_aa == "enabled" end),
       disks: $disks}
    | . as $P
    # The wanted rule, judged by the one shared lh_admits the replica and
    # placement doors read.
    | {sel: $P.disk_sel, node_selector: $P.want_ns,
       allow_empty: ($allow_empty == "true"), allow_empty_node: ($allow_empty_node == "true")} as $want_rule
    | def admits($d): $d | lh_admits($want_rule);
      .admitted = ([$disks[] | select(.schedulable and admits(.)) | {node, name, uuid, type, tags, node_tags, zone}] | sort_by(.node, .name))
    | .skipped = ([$disks[] | select((.schedulable | not) and admits(.)) | {node, name, why}] | sort_by(.node, .name))
    | .replicas = ([$r[0].items[] | .spec.diskID as $u
        | ([$disks[] | select(.uuid == $u)] | first) as $d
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

[ "$(q '.cur_ns == .want_ns')" = false ] \
    || refuse "$VOL already reads nodeSelector $(q '.want_ns | tojson'); an applied plan cannot run twice"
[ "$(q .backing_image)" = "" ] \
    || refuse "$VOL is built on backing image $(q .backing_image); Longhorn also places a replica by that image's own disk constraints, which this door does not judge, so it cannot say which disks are places"
[ "$(q '.places >= .count')" = true ] \
    || refuse "under nodeSelector $(q '.want_ns | tojson') with diskSelector $(q '.disk_sel | tojson'), same-node copies $( [ "$(q .node_soft)" = true ] && echo allowed || echo refused) and same-disk copies $( [ "$(q .disk_soft)" = true ] && echo allowed || echo refused), Longhorn has $(q .places) place(s) ($(q .place_word)) on healthy nodes for $(q .count) replicas of $VOL, so a rebuild would be stranded; admitted: $(q '[.admitted[] | "\(.node)/\(.name)"] | join(", ") | if . == "" then "none" else . end'); skipped: $(q '[.skipped[] | "\(.node)/\(.name) (\(.why | join("; ")))"] | join(", ") | if . == "" then "none" else . end') — tag a node first (plan-a-longhorn-node-tags)"

{
    echo 'plan: set-volume-node-selector'
    echo "volume: $VOL (uid $(q .uid)), $(q .count) replicas, dataEngine $(q .engine)"
    echo "nodeSelector: $(q '.cur_ns | tojson') -> $(q '.want_ns | tojson')"
    echo "diskSelector: $(q '.disk_sel | tojson') (kept)"
    echo "replicaSoftAntiAffinity: $(q .node_aa) (kept; same-node copies $( [ "$(q .node_soft)" = true ] && echo allowed || echo refused))"
    echo "replicaDiskSoftAntiAffinity: $(q .disk_aa) (kept; same-disk copies $( [ "$(q .disk_soft)" = true ] && echo allowed || echo refused))"
    echo "replicaZoneSoftAntiAffinity: $(q .zone_rule) (same-zone copies $( [ "$(q .zone_soft)" = true ] && echo allowed || echo refused))"
    echo "places: $(q .places) ($(q .place_word)) for $(q .count) replicas"
    echo '== replicas (signed) =='
    jq -r '.replicas[] | "\(.name) on \(.node) disk \(.disk): \(if .admitted then "admitted"
        elif .skipped then "NOT admitted — the rule'"'"'s tags match but the scheduler would skip this disk (\(.why | join("; "))); the replica stays, and Longhorn rebuilds none here while that holds"
        else "NOT admitted — stays until a replica verb retires it; never rebuilt there" end)"' "$WORK/facts.json"
    echo '== disks the new rule admits (signed) =='
    jq -r '.admitted[] | "\(.node)/\(.name) uuid \(.uuid) type \(.type) tags \(.tags | tojson) node tags \(.node_tags | tojson) zone \(if .zone == "" then "unlabelled" else .zone end)"' "$WORK/facts.json"
    echo '== disks the rule'"'"'s tags admit but the scheduler would skip (signed) =='
    jq -r 'if .skipped == [] then "none" else .skipped[] | "\(.node)/\(.name): \(.why | join("; "))" end' "$WORK/facts.json"
    echo 'not judged: free space and size. Longhorn checks them when it places a replica; the replica verbs judge growth headroom when one moves.'
    echo 'effect: Longhorn places every NEW replica of this volume only on a node carrying every tag of the nodeSelector. No replica is moved, detached or deleted.'
    echo "command: one JSON patch of volumes.longhorn.io/$VOL, testing its uid and every spec field this plan signs as read at apply time (replica count, diskSelector, nodeSelector, the three anti-affinity values, dataEngine, backingImage; an absent one as absent), and setting spec.nodeSelector."
    echo "inverse: render and approve a fresh plan for $(q '.cur_ns | if . == [] then "none" else join(",") end')."
} > "$WORK/plan"
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"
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
echo "$ME: plan $APPROVED still holds — setting nodeSelector of $VOL to $(q '.want_ns | tojson')"
# volume.json is still the read the plan above hashed to the approval.
SIGNED='["numberOfReplicas", "diskSelector", "nodeSelector", "replicaSoftAntiAffinity", "replicaDiskSoftAntiAffinity", "replicaZoneSoftAntiAffinity", "dataEngine", "backingImage"]'
cp "$WORK/volume.json" "$WORK/signed.json" || unread 'the signed read could not be kept beside the patch'
PATCH="$(jq -c --slurpfile v "$WORK/signed.json" --argjson signed "$SIGNED" "$LONGHORN_LEDGER_JQ"'
    lh_holds($v[0]; $signed)
    + [{op: (if .cur_ns_key then "replace" else "add" end), path: "/spec/nodeSelector", value: .want_ns}]' "$WORK/facts.json")" \
    || unread 'the patch could not be written from the signed read; nothing was patched'
RULE='((.spec.nodeSelector // []) | unique)'
WANT_RULE="$(q '.want_ns | tojson')"
CUR_RULE="$(q '.cur_ns | tojson')"
same_volume() {
    [ "$(jq -r .metadata.uid "$WORK/volume.json")" = "$(q .uid)" ] \
        || unread "$VOL now reads uid $(jq -r .metadata.uid "$WORK/volume.json"), not the signed $(q .uid)"
}
# shellcheck disable=SC2086
if ! $K patch volumes.longhorn.io "$VOL" -n "$LH" --type=json -p "$PATCH" --request-timeout=20s 2> "$WORK/patch.err"; then
    cat "$WORK/patch.err" >&2
    SENT=failed
    answer=none
    grep -qE '^(The request is invalid|Error from server \((Invalid|Conflict|Forbidden|NotFound|BadRequest)\))' "$WORK/patch.err" \
        && answer=refused
    read_volume
    same_volume
    jq -r -n --slurpfile was "$WORK/signed.json" --slurpfile now "$WORK/volume.json" --argjson signed "$SIGNED" \
        --arg me "$ME" "$LONGHORN_LEDGER_JQ"'"\($me): read again after the failed patch: " + lh_moved($was[0]; $now[0]; $signed)' >&2 \
        || echo "$ME: read again after the failed patch: which signed field moved could not be judged" >&2
    got="$(jq -c "$RULE" "$WORK/volume.json")"
    seen="at $(date -u +%H:%M:%SZ) $VOL read nodeSelector"
    [ "$answer" = refused ] && [ "$got" = "$CUR_RULE" ] \
        && fail "the server REFUSED the compare-and-set patch (its answer is above), and $seen $got, as before: this approval did not change it; re-render plan-a-volume-node-selector before any further action"
    [ "$got" = "$WANT_RULE" ] \
        && unread "$seen the approved $got, so this run cannot say whether that is its write or another's"
    [ "$answer" = none ] && [ "$got" = "$CUR_RULE" ] \
        && unread "no definite answer came back (the error is above) and $seen $got, as before; a request with no answer can still apply"
    unread "$seen $got, which is neither the old $CUR_RULE nor the approved one"
fi
SENT=acknowledged
start="$(date -u +%s)"
while :; do
    read_volume
    same_volume
    got="$(jq -c "$RULE" "$WORK/volume.json")"
    if [ "$got" = "$WANT_RULE" ]; then
        echo "$ME: $VOL reads back nodeSelector $got (was $CUR_RULE)"
        exit 0
    fi
    elapsed=$(($(date -u +%s) - start))
    [ "$elapsed" -lt "$WAIT_S" ] \
        || unread "for ${elapsed}s after the server accepted it, $VOL read nodeSelector $got, not the approved $WANT_RULE (another writer, or a read that lags)"
    sleep 5
done
