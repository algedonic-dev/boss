#!/usr/bin/env bash
# tag-longhorn-node.sh — set the tags of ONE Longhorn node, through a
# rendered plan a passkey signs. The ops verbs `plan-a-longhorn-node-tags`
# (--plan) and `set-longhorn-node-tags` (the write).
#
#   tag-longhorn-node.sh --plan <node> <tags>
#   tag-longhorn-node.sh <node> <tags> <plan-sha256>
#
# WHY IT EXISTS (backlog e4fdfd80, slice 1). Plan A step 4 (a4f981e4,
# decision_20261207T1450Z_david_plan_a_go) pins the system of record's volume
# to w-3 with a nodeSelector, and Longhorn admits a node to a nodeSelector
# only when the node carries every tag it names. Measured on origin/main
# 3b3c7e09a1 (2026-12-07, triage run aeb033a5): node tags came only from
# the Talos annotation node.longhorn.io/default-node-tags (w-1, w-2 and
# w-4 declare dev-build; w-3 and the control planes none),
# read-longhorn-node-tags only reads, and set-longhorn-disk-tags writes
# DISK tags. No door set a Longhorn node's spec.tags. This is that door,
# the node sibling of longhorn-disk-tags.sh, in its shape (design
# 17835005: requires_approval, plan_verb, the signed plan's sha256 as the
# write's last argument; the write patches nothing unless today's plan
# hashes to it).
#
# THE BOUND is this script's, never a parameter beyond the two it checks:
#   * THE NODE is one the estate registry declares as a talos-worker, and
#     the cluster agrees — its address and no control-plane label
#     (cluster-node-lib.sh, before any door opens).
#   * THE TAGS are one of ADMITTED_TAGS, spelled exactly: durable (the
#     word the disk-tag door gives a disk that keeps the record),
#     dev-build (what Talos declares on the build workers), both, and
#     `none` for the untagged node. Any other spelling, order or repeat
#     is refused.
#   * Longhorn reads the node Ready=True and Schedulable=True: tags on a
#     node Longhorn does not read could not be read back.
#   * THE TAGS CHANGE: a node already carrying them is refused, which is
#     also how a second run of an applied plan is refused.
#   * NO TAG TALOS DECLARES IS DROPPED. A tag the node's Talos annotation
#     node.longhorn.io/default-node-tags names stays in the tags after;
#     dropping it here would leave the node's config saying one thing and
#     Longhorn another. Change the Talos patch for that.
#   * NO PLACED REPLICA IS STRANDED. Longhorn moves nothing when a node's
#     tags change, and will not rebuild a replica on a node its volume's
#     nodeSelector no longer admits. So every replicas.longhorn.io on the
#     node (by spec.nodeID) must belong to a volume whose
#     spec.nodeSelector the new tags still hold. A volume with NO
#     nodeSelector is judged by Longhorn's allow-empty-node-selector-volume,
#     READ here and never assumed: true, it places on a node whatever its
#     tags; false, only on an untagged node. An unreadable setting is
#     CANNOT ANSWER; one Longhorn does not hold is refused, named; a
#     replica naming a volume the list does not hold cannot be judged.
#
# THE PLAN (stdout; sha256 on stderr as `plan-sha256:`) names the node,
# its address, role and Node uid, the tags Talos declares, the node's
# spec now (the compare-and-set's value), its tags now and after, the
# setting's value, every volume with a replica on the node and its
# nodeSelector, the volumes with a nodeSelector the tags newly admit or
# no longer admit, the one patch and the read-back. No clock and no
# replica name or count in the bytes.
#
# THE WRITE is one `kubectl patch nodes.longhorn.io --type=json`: a `test`
# that spec is still exactly the spec the plan read, then a `replace` of
# spec.tags (an `add` when the record has no tags key). A compare-and-set:
# a node whose spec changed between the render and the patch fails the
# patch. Nothing else is written; nothing is moved or deleted.
#
# THE EFFECT IS READ BACK. Every BOSS_LONGHORN_NODE_POLL_S (default 10) up
# to BOSS_LONGHORN_NODE_WAIT_S (default 300): only when spec.tags reads
# the planned tags, every other field of the spec reads as the plan did,
# and Longhorn reads the node Ready=True and Schedulable=True is the line
# the verb file declares as `effect` printed. Otherwise exit 1 saying the
# tags are NOT proven, with what was read; the patch stands, and its
# inverse is this verb again with the tags before.
#
# NO EVIDENCE IS NOT A PASS: a read that could not look is CANNOT ANSWER
# and exit 1, never a plan. Exit 78 is a refusal.
set -uo pipefail

ME=set-longhorn-node-tags
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/forge/cluster-node-lib.sh
. "$HERE/cluster-node-lib.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

LH=longhorn-system
# The one definition of what a packet may ask for.
ADMITTED_TAGS='durable dev-build dev-build,durable none'
# The Longhorn setting that decides where a volume with no nodeSelector
# may place, and the annotation Talos declares a node's tags in.
EMPTY_SEL_SETTING=allow-empty-node-selector-volume
ANNOTATION=node.longhorn.io/default-node-tags

unread() { node_fail "CANNOT ANSWER — $* — an unread node has no plan, and nothing was written"; }

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    ME=plan-a-longhorn-node-tags
    shift
    [ $# -eq 2 ] || node_refuse "usage: tag-longhorn-node.sh --plan <node> <tags> — the plan takes the node and the tags, and nothing else"
else
    [ $# -eq 3 ] || node_refuse "usage: tag-longhorn-node.sh <node> <tags> <plan-sha256> — this patches only an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-longhorn-node-tags verb)"
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || node_refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
NODE="$1"
TAGS="$2"
node_check_id "$NODE"
admitted=0
for t in $ADMITTED_TAGS; do
    [ "$TAGS" = "$t" ] && admitted=1
done
[ "$admitted" -eq 1 ] || node_refuse "the tags must be one of: $ADMITTED_TAGS (exactly so spelled; none is the untagged node), got '$TAGS'"
command -v jq >/dev/null 2>&1 || node_fail "jq is not on PATH — nothing can be read, and no evidence is not a plan"

if [ "$TAGS" = none ]; then
    WANT='[]'
else
    WANT="$(jq -c -n --arg t "$TAGS" '$t | split(",")')"
fi
SAID="[$(jq -r -n --argjson w "$WANT" '$w | join(", ")')]"
WAIT_S="${BOSS_LONGHORN_NODE_WAIT_S:-300}"
POLL_S="${BOSS_LONGHORN_NODE_POLL_S:-10}"
case "${WAIT_S:-empty}${POLL_S:-empty}" in
    *[!0-9]*) node_fail "BOSS_LONGHORN_NODE_WAIT_S and BOSS_LONGHORN_NODE_POLL_S must be whole seconds, got '$WAIT_S' and '$POLL_S'" ;;
esac

WORK="$(mktemp -d)" || node_fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# --- the registry, the door, the cluster's agreement --------------------------
node_read_registry "$NODE"
node_require_worker "$NODE"
node_door
node_read_cluster "$NODE"

# k_get <file> <args…> — one kubectl get into $WORK/<file>, read as a
# document or CANNOT ANSWER. NotFound is returned as status 2.
k_get() {
    local f="$1"
    shift
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if ! $K get "$@" -o json --request-timeout=30s > "$WORK/$f" 2> "$WORK/$f.err"; then
        if grep -q 'NotFound' "$WORK/$f.err"; then
            return 2
        fi
        unread "kubectl get $*: $(tr '\n' ' ' < "$WORK/$f.err" | cut -c1-300)"
    fi
    jq_doc_file "$WORK/$f" || unread "kubectl get $* answered no document"
}

# --- the plan -----------------------------------------------------------------
render() {
    local cond now declared dropped held judged admits empty uid
    k_get lh.json nodes.longhorn.io "$NODE" -n "$LH"
    [ $? -eq 2 ] && node_refuse "Longhorn runs no node $NODE (nodes.longhorn.io $NODE in $LH is NotFound) — there is no node here to tag"
    jq_doc_file "$WORK/lh.json" || unread "nodes.longhorn.io $NODE answered no document"
    [ "$(jq -r '.metadata.name // ""' "$WORK/lh.json")" = "$NODE" ] || unread "nodes.longhorn.io $NODE did not read back as that node"
    jq -e '(.spec | type == "object") and ((.spec.tags // []) | type == "array" and all(type == "string"))' "$WORK/lh.json" > /dev/null 2>&1 \
        || unread "nodes.longhorn.io $NODE carries no spec with a list of tags"
    cond="$(jq -r '
        def cond($t): [(.status.conditions // [])[] | select(.type == $t)][0] // {status: "unreported"};
        cond("Ready") as $r | cond("Schedulable") as $s
        | if $r.status == "True" and $s.status == "True" then "ok"
          else "Ready=\($r.status) (\($r.reason // "")) and Schedulable=\($s.status) (\($s.reason // ""))" end' "$WORK/lh.json")"
    [ "$cond" = ok ] || node_refuse "Longhorn reads node $NODE $cond — tags set on a node Longhorn does not read Ready and Schedulable could not be read back; repair the node first"

    now="$(jq -c '.spec.tags // []' "$WORK/lh.json")"
    [ "$(jq -c -n --argjson n "$now" '$n | unique')" != "$WANT" ] \
        || node_refuse "Longhorn node $NODE already carries tags $SAID — nothing to change (or this plan already ran)"
    NOW_SAID="[$(jq -r -n --argjson w "$now" '$w | join(", ")')]"
    NOW_ARG="$(jq -r -n --argjson w "$now" 'if $w == [] then "none" else $w | unique | join(",") end')"

    # What Talos declares for the node: a tag it names is not dropped here.
    declared="$(jq -c --arg a "$ANNOTATION" '(.metadata.annotations // {})[$a] // "[]"
        | (fromjson? // "unparsed") | if type == "array" and all(type == "string") then unique else "unparsed" end' "$WORK/node.json")" \
        || unread "the Node $NODE did not read as an object"
    [ "$declared" != '"unparsed"' ] \
        || unread "the Node $NODE carries annotation $ANNOTATION as '$(jq -r --arg a "$ANNOTATION" '.metadata.annotations[$a]' "$WORK/node.json" | cut -c1-100)', not a JSON list of tags"
    DECLARED_SAID="[$(jq -r -n --argjson w "$declared" '$w | join(", ")')]"
    dropped="$(jq -r -n --argjson d "$declared" --argjson w "$WANT" '$d - $w | join(", ")')"
    [ -z "$dropped" ] \
        || node_refuse "Talos declares $ANNOTATION $DECLARED_SAID on $NODE, and tags $SAID would drop $dropped — the node's config and Longhorn would disagree; change the Talos patch, or keep the tag"

    k_get setting.json settings.longhorn.io "$EMPTY_SEL_SETTING" -n "$LH"
    [ $? -eq 2 ] && node_refuse "Longhorn holds no setting $EMPTY_SEL_SETTING (settings.longhorn.io $EMPTY_SEL_SETTING in $LH is NotFound) — whether a tagged node still takes replicas of a volume with no nodeSelector is not known on this Longhorn, and is not assumed"
    EMPTY_SEL="$(jq -r --arg s "$EMPTY_SEL_SETTING" 'if .metadata.name == $s and (.value | type == "string") then .value else "unread" end' "$WORK/setting.json")"
    case "$EMPTY_SEL" in
        true | false) ;;
        *) unread "settings.longhorn.io $EMPTY_SEL_SETTING reads '$EMPTY_SEL', neither true nor false" ;;
    esac

    # The replicas on the node, and whether the new tags still hold each
    # one's volume's nodeSelector — or, for a volume with none, whether
    # the setting lets a node with those tags take it.
    k_get replicas.json replicas.longhorn.io -n "$LH"
    [ $? -eq 2 ] && unread "replicas.longhorn.io answered NotFound"
    k_get volumes.json volumes.longhorn.io -n "$LH"
    [ $? -eq 2 ] && unread "volumes.longhorn.io answered NotFound"
    jq -c --slurpfile vols "$WORK/volumes.json" --arg n "$NODE" --argjson want "$WANT" \
        --argjson anywhere "$EMPTY_SEL" '
        ([$vols[0].items[] | {key: .metadata.name, value: ((.spec.nodeSelector // []) | unique)}] | from_entries) as $sel
        | [.items[] | . as $r
           | select(($r.spec.nodeID // "") == $n)
           | ($r.spec.volumeName // "") as $v
           | ($sel[$v] // []) as $s
           | {replica: $r.metadata.name, volume: $v, known: ($sel | has($v)), selects: $s,
              strands: (if $s == [] then ($anywhere | not) and $want != [] else $s - $want != [] end)}]' "$WORK/replicas.json" > "$WORK/held.json" 2> "$WORK/held.jq" \
        || unread "the replica and volume lists would not parse: $(tr '\n' ' ' < "$WORK/held.jq" | cut -c1-200)"
    held="$(jq -r '[.[] | select(.known | not) | "replica \(.replica) names volume \(.volume)"] | join("; ")' "$WORK/held.json")"
    [ -z "$held" ] || unread "$held, which the volume list does not hold — a replica whose volume cannot be read cannot be judged"
    held="$(jq -r --arg w "$SAID" --arg s "$EMPTY_SEL_SETTING" '[.[] | select(.strands)
        | if .selects == []
          then "replica \(.replica) of volume \(.volume), which names no nodeSelector, and with \($s) false Longhorn places it only on an untagged node"
          else "replica \(.replica) of volume \(.volume), whose nodeSelector \(.selects | tojson) tags \($w) would not hold" end] | join("; ")' "$WORK/held.json")"
    [ -z "$held" ] || node_refuse "retagging $NODE would strand what is placed on it: $held — Longhorn moves nothing when tags change and will not rebuild there; move the replica first or keep the tag"
    jq -c -S '.spec' "$WORK/lh.json" > "$WORK/spec.json"

    judged="$(jq -r 'unique_by(.volume) | .[] | "  volume \(.volume): nodeSelector \(.selects | tojson)"' "$WORK/held.json")"
    admits="$(jq -r --argjson now "$(jq -c -n --argjson n "$now" '$n | unique')" --argjson want "$WANT" '
        [.items[] | {v: .metadata.name, s: ((.spec.nodeSelector // []) | unique)} | select(.s != [])] | sort_by(.v)
        | [(.[] | select((.s - $want == []) and (.s - $now != [])) | "newly admit volume \(.v) (nodeSelector \(.s | tojson))"),
           (.[] | select((.s - $now == []) and (.s - $want != [])) | "no longer admit volume \(.v) (nodeSelector \(.s | tojson)), which has no replica here")]
        | if . == [] then "admit exactly the volumes with a nodeSelector the tags now admit" else join("; ") end' "$WORK/volumes.json")"
    if [ "$EMPTY_SEL" = true ]; then
        empty="A volume with no nodeSelector places on this node whatever its tags, because $EMPTY_SEL_SETTING reads true."
    elif [ "$WANT" = '[]' ]; then
        empty="$EMPTY_SEL_SETTING reads false, so a volume with no nodeSelector places only on an untagged node: untagged, this node takes such replicas again."
    else
        empty="$EMPTY_SEL_SETTING reads false, so a volume with no nodeSelector places only on an untagged node: tagged $SAID, this node takes no replica of one, and holds none now."
    fi

    uid="$(jq -r '.metadata.uid // "none"' "$WORK/node.json")"
    {
        echo "plan: set-longhorn-node-tags"
        echo "node: $NODE"
        echo "address: $NODE_ADDRESS"
        echo "estate role: $NODE_ROLE"
        echo "kubernetes node uid: $uid"
        echo "talos declares: $DECLARED_SAID (annotation $ANNOTATION; a tag it names is kept)"
        echo "longhorn node $NODE: Ready=True, Schedulable=True, allowScheduling $(jq -r '.spec.allowScheduling' "$WORK/lh.json"), $(jq -r '.spec.disks // {} | length' "$WORK/lh.json") disk(s)"
        echo "tags now: $NOW_SAID"
        echo "tags after: $SAID"
        echo "longhorn setting $EMPTY_SEL_SETTING: $EMPTY_SEL (settings.longhorn.io in $LH, read with this plan)"
        echo "replicas: every replica on $NODE belongs to a volume the tags after still place there (a volume's nodeSelector is the tags a node must carry for Longhorn to place its replicas there). The volumes with a replica on $NODE:"
        echo "${judged:-  none}"
        echo "placement: tags move nothing that is already placed. On this node, the tags after $admits. $empty No disk and no other node changes."
        echo "command: kubectl patch nodes.longhorn.io $NODE -n $LH --type=json — test that spec is still exactly the spec below, set spec.tags to $SAID; the one field this writes. Nothing is moved and nothing is deleted."
        echo "read-back: until spec.tags reads $SAID, every other field of the spec reads as below, and Longhorn reads $NODE Ready=True and Schedulable=True."
        echo "spec before (the compare-and-set's value): $(cat "$WORK/spec.json")"
    } > "$WORK/plan"
}

render
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"
echo "$ME: live, not signed: $(jq 'length' "$WORK/held.json") replica(s) on $NODE" >&2

if [ "$PLAN" -eq 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write --------------------------------------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    node_refuse "today's plan for $NODE (above) hashes to $HASH, not the approved plan $APPROVED — the node's spec, the tags asked for or what is placed on the node moved since the plan was signed. Nothing was patched; render and approve it again"
fi
cat "$WORK/plan"
echo
echo "$ME: plan $APPROVED still holds — setting the tags of Longhorn node $NODE to $SAID"

PATCH="$(jq -c -n --slurpfile s "$WORK/spec.json" --argjson want "$WANT" '
    [{op: "test", path: "/spec", value: $s[0]},
     {op: (if $s[0] | has("tags") then "replace" else "add" end), path: "/spec/tags", value: $want}]')" \
    || node_fail "could not compose the patch — nothing was written"
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K patch nodes.longhorn.io "$NODE" -n "$LH" --type=json -p "$PATCH" --request-timeout=20s \
        > "$WORK/patch.out" 2> "$WORK/patch.err"; then
    sed 's/^/    /' "$WORK/patch.err" >&2
    node_fail "kubectl patch nodes.longhorn.io $NODE did not succeed (its words above) — this run cannot say the tags were set; read the node again with plan-a-longhorn-node-tags before anything else"
fi
sed 's/^/    /' "$WORK/patch.out"
echo "$ME: Longhorn accepted tags $SAID for node $NODE — reading it back (up to ${WAIT_S}s: the node's tags, every other field of its spec unchanged, and Longhorn's Ready and Schedulable for $NODE)"

# --- the read-back ------------------------------------------------------------
start="$(date -u +%s)"
said="not read yet"
while :; do
    # shellcheck disable=SC2086
    if $K get nodes.longhorn.io "$NODE" -n "$LH" -o json --request-timeout=20s > "$WORK/back.json" 2> "$WORK/back.err" \
        && jq_doc_file "$WORK/back.json"; then
        said="$(jq -r --slurpfile before "$WORK/spec.json" --argjson want "$WANT" '
            def cond($t): [(.status.conditions // [])[] | select(.type == $t)][0] // {status: "unreported"};
            if (.spec.tags // []) != $want then "spec.tags reads [\((.spec.tags // []) | join(", "))]"
            elif (.spec | del(.tags)) != ($before[0] | del(.tags)) then "another field of the spec changed: \(.spec | del(.tags) | tojson) against \($before[0] | del(.tags) | tojson)"
            else cond("Ready") as $r | cond("Schedulable") as $s
              | if $r.status != "True" or $s.status != "True"
                then "Longhorn reads the node Ready=\($r.status) (\($r.reason // "")) and Schedulable=\($s.status) (\($s.reason // ""))"
                else "OK" end
            end' "$WORK/back.json" 2> "$WORK/back.jq")" || said="the Longhorn node would not parse: $(tr '\n' ' ' < "$WORK/back.jq" | cut -c1-200)"
    else
        said="the Longhorn node did not read: $(tr '\n' ' ' < "$WORK/back.err" | cut -c1-200)"
    fi
    elapsed=$(($(date -u +%s) - start))
    if [ "$said" = OK ]; then
        # The tags as the packet spelled them (one of ADMITTED_TAGS): a
        # bracket here would read as a class to the effect pin.
        echo "$ME: Longhorn node $NODE is tagged $TAGS — read back: Ready=True, Schedulable=True, and its disks and every other field of its spec unchanged (after ${elapsed}s)"
        exit 0
    fi
    if [ "$elapsed" -ge "$WAIT_S" ]; then
        node_fail "Longhorn accepted tags $SAID for node $NODE, and after ${elapsed}s they are NOT proven: $said. The patch stands — read it with read-longhorn-node-tags $NODE, and if they must go, the tags before are $ME $NODE $NOW_ARG"
    fi
    sleep "$POLL_S"
done
