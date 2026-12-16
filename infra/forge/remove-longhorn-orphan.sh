#!/usr/bin/env bash
# remove-longhorn-orphan.sh — remove ONE named Longhorn replica-data orphan
# on a Talos node, through a rendered plan a passkey signs. The ops verbs
# `plan-a-longhorn-orphan-removal` (--plan) and `remove-longhorn-orphan`
# (the write).
#
#   remove-longhorn-orphan.sh --plan <node> <orphan>
#   remove-longhorn-orphan.sh <node> <orphan> <plan-sha256>
#
# WHY IT EXISTS (backlog 7aeae95b, design 3627da44). Alarm 95ef7f0e
# (disk_tight:cp-1) has had no reclaim door since 2026-11-10: node-disk-usage
# names about 106 GiB of cp-1's nodefs that nothing it reads accounts for,
# and seven replica orphans beside it (ops c968ecd6, 2026-12-13T10:45Z),
# each reading owner cp-1, DataCleanable True, Error False, its volume
# whole without it. Longhorn records a replica data directory no replica
# owns as an orphans.longhorn.io object, and deleting that object is the
# controller's own supported way to remove the directory: in Longhorn
# v1.11.3 (orphan_controller.go, read 2026-12-13 by run 7be90bbf) the
# owner node's orphan controller deletes the data on the object's
# finalizer when DataCleanable is True, and otherwise removes the object
# and LEAVES the data. No door deleted one. Design 3627da44's Q1 (David,
# 2026-11-22) permits engineering exactly this — one named object per
# signed plan, his passkey on every destructive run — and REFUSED
# control-plane targets until a separate scope decision and ownership
# evidence were recorded. Both are now: design 649827d1's Q1 (David,
# 2026-11-30) grants this door a control-plane scope limited to bytes a
# named controller disowns — a replica directory Longhorn lists under no
# volume is one — with his passkey on each exact plan, one node per run,
# and never while another control-plane member is NotReady; never etcd,
# Talos system paths or any byte whose owner the attribution read did not
# name. The ownership evidence is the orphan's own record, which
# node-disk-usage prints and this script judges (car 2d28fc01: owner,
# DataCleanable, Error). So a control plane is taken here with ONE more
# conjunct than a worker: every control-plane Node, its own included, reads Ready=True,
# judged at the plan AND again at the write, and named in the signed bytes.
# The control-plane scope changed two calls, not one (review 9acafd9b F5):
# node_require_worker became node_require_talos and node_read_cluster
# became node_agree_cluster, which still refuses a registry row and a
# cluster label that disagree. It authorizes no cleanup: each run is its
# own approval.
#
# THE SHAPE is design 17835005's, as the longhorn-disk family's: the verb
# file declares requires_approval and names plan-a-longhorn-orphan-removal
# as its plan_verb, so the runner renders this script's --plan onto the
# request's approve step and hands the write sha256 of the SIGNED plan.
# The write re-renders and deletes nothing unless today's plan hashes to
# it.
#
# THE BOUND is this script's, never a parameter beyond the one it checks:
#   * THE ORPHAN is one orphans.longhorn.io object in longhorn-system,
#     named orphan-<64 hex> (Longhorn's own naming), not being deleted,
#     carrying a uid and a resourceVersion to bind the delete to.
#   * IT IS REPLICA DATA: spec.orphanType is `replica` and its DataName is
#     pvc-<uuid>-<8 hex>, a replica directory's name. An instance orphan,
#     or a name of any other shape, is not what this removes.
#   * ITS NODE IS A TALOS NODE THE RECORDS AGREE ON: the node named is
#     the orphan's own spec.nodeID, one the estate registry declares as a
#     talos-worker or talos-control-plane (judged before any door opens)
#     and the cluster agrees on (address, and a control-plane label
#     exactly when the registry says control plane; cluster-node-lib.sh).
#     The node is named as every node verb names it
#     (the-controls-are-bounded-verbs.sh), so the approver sees it.
#   * A CONTROL PLANE IS TAKEN ONLY WITH ITS PEERS UP (design 649827d1
#     Q1): the cluster lists its control-plane Nodes, the node named is
#     among them, the list names exactly the control planes the estate
#     registry declares unretired (review 701b4e08 F1: a member whose
#     Node is gone or unlabelled is absent from the list, not NotReady in
#     it, and is refused by name), and every one reads Ready=True (Q1 says every OTHER;
#     its own is asked too, a NotReady member being one fewer for etcd
#     however it is counted). A list that could
#     not be read, or is empty, is CANNOT ANSWER. Each one's Ready is in
#     the signed plan, so a peer that went NotReady after the signature
#     changes the hash and the write is refused; the list is read once
#     more just before the delete (F2), and printed after the settle as
#     evidence beside the effect (F4). A worker reads no list.
#   * ITS CONTROLLER WILL DELETE THE DATA: status.ownerID is that node,
#     DataCleanable reads True and Error does not read True. Longhorn's
#     node for it reads Ready=True (the owner's manager runs the
#     finalizer), and the orphan's DiskUUID, which must not be empty
#     (review 9acafd9b F6), is a disk that node reports at the orphan's
#     DiskPath — an orphan on a disk Longhorn no longer records has no
#     controller to delete it.
#   * NOTHING OWNS THE DIRECTORY: no replica ANYWHERE in the cluster
#     names the orphan's DataName as its spec.dataDirectoryName (review
#     9acafd9b F1: Longhorn matches a replica to its directory by disk,
#     not by node, so a record on another node naming it is not counted
#     as a surviving copy), and none on the node names no directory (it
#     could be this one). Engines are not read: an engine's replicas are
#     replicas.longhorn.io objects, so a directory no replica names is one
#     no engine serves.
#   * ITS VOLUME IS WHOLE WITHOUT IT: the volume whose name the DataName
#     begins with (DataName less its last `-<8 hex>`) is listed, attached,
#     reads robustness healthy and has at least spec.numberOfReplicas (one
#     or more) replicas healthy by the tree's one definition, lh_healthy
#     in infra/lib/longhorn-ledger.sh (healthyAt set, not failed, ACTIVE,
#     not being deleted; review 9acafd9b F2), each under a named directory
#     that is some OTHER one. A count or a state Longhorn does not report
#     is a refusal, never whole.
#   * THE CONTROLLER IS ONE THIS WAS READ AGAINST: Longhorn's setting
#     current-longhorn-version reads v1.11.3. The finalizer's behaviour is
#     a fact of that version's code; another version is re-read first.
#
# THE PLAN (stdout; sha256 on stderr as `plan-sha256:`) names the orphan,
# its uid, node, address, role and Node uid, its disk and directory, the
# controller's owner and conditions, the volume and the replicas that keep
# it whole, the one delete and the read-back. No clock, no resourceVersion
# and no live figure in the bytes: the resourceVersion binds the delete as
# a write-time precondition instead (retire-volume-replica's rule, review
# c08384ab), and nodefs used rides stderr. Once applied the object is
# gone, so a second run of the same approval re-renders to a refusal: at
# most once.
#
# THE WRITE is ONE delete of the named orphan whose DeleteOptions
# preconditions carry the uid and resourceVersion the write's own re-read
# listed for it (review 6cb8e17b's rule): the server deletes exactly the
# object judged, and an orphan replaced or written since is refused, not
# deleted. Nothing else is written; no file is touched by this script —
# the directory is the controller's to remove.
#
# THE EFFECT IS READ BACK. Every BOSS_LONGHORN_ORPHAN_POLL_S (default 10)
# up to BOSS_LONGHORN_ORPHAN_WAIT_S (default 300): the orphan, until it is
# NotFound (its finalizer ran). Then, after BOSS_LONGHORN_ORPHAN_SETTLE_S
# (default 60), once more: a directory the controller failed to delete is
# recorded again under the SAME name (Longhorn names an orphan by a hash of
# its node, disk and data), so the same name under a new uid is a FAILURE
# saying the data is not proven removed. Then the volume, which must
# still read healthy with its wanted count. Only then is the line the verb
# file declares as `effect` printed, with nodefs used before and after
# from the kubelet's /stats/summary (unread is said, never zero). The
# figure is evidence beside the effect, never its proof: the kubelet
# caches its summary, and an orphan's bytes were never measured
# (node-disk-usage: "an Orphan object carries no size").
#
# NO EVIDENCE IS NOT A PASS: a read that could not look is CANNOT ANSWER
# and exit 1, never a plan. Exit 78 is a refusal (the request was wrong,
# or is no longer true).
set -uo pipefail

ME=remove-longhorn-orphan
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/forge/cluster-node-lib.sh
. "$HERE/cluster-node-lib.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"
# LONGHORN_LEDGER_JQ: lh_healthy, the tree's one definition of a copy.
# shellcheck source=infra/lib/longhorn-ledger.sh
. "$HERE/../lib/longhorn-ledger.sh"

LH=longhorn-system
ORPHAN_RE='^orphan-[0-9a-f]{64}$'
DATA_RE='^pvc-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}-[0-9a-f]{8}$'
# The Longhorn whose orphan controller this was read against (run
# 7be90bbf, 2026-12-13); the cluster ran it on 2026-12-13 (ops c968ecd6).
SUPPORTED_LONGHORN=v1.11.3

UNREAD_SAYS="an unread record has no plan, and nothing was deleted"
unread() { node_fail "CANNOT ANSWER — $* — $UNREAD_SAYS"; }

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 2 ] || node_refuse "usage: remove-longhorn-orphan.sh --plan <node> <orphan> — the plan takes the node and the orphan's name and nothing else; its disk and volume are read from Longhorn, never named"
else
    [ $# -eq 3 ] || node_refuse "usage: remove-longhorn-orphan.sh <node> <orphan> <plan-sha256> — this deletes only an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-longhorn-orphan-removal verb)"
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || node_refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
# The node is named as every node verb names it (the-controls-are-bounded-
# verbs.sh), and must be the orphan's own spec.nodeID: the packet says where,
# the record must agree, and the Talos-node bound is judged before any door.
NODE="$1"
ORPHAN="$2"
node_check_id "$NODE"
[[ "$ORPHAN" =~ $ORPHAN_RE ]] || node_refuse "the orphan must be Longhorn's orphan-<64 hex> name, got '$ORPHAN'"
command -v jq >/dev/null 2>&1 || node_fail "jq is not on PATH — nothing can be read, and no evidence is not a plan"

WAIT_S="${BOSS_LONGHORN_ORPHAN_WAIT_S:-300}"
POLL_S="${BOSS_LONGHORN_ORPHAN_POLL_S:-10}"
SETTLE_S="${BOSS_LONGHORN_ORPHAN_SETTLE_S:-60}"
case "${WAIT_S:-empty}${POLL_S:-empty}${SETTLE_S:-empty}" in
    *[!0-9]*) node_fail "BOSS_LONGHORN_ORPHAN_WAIT_S, _POLL_S and _SETTLE_S must be whole seconds, got '$WAIT_S', '$POLL_S' and '$SETTLE_S'" ;;
esac

WORK="$(mktemp -d)" || node_fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# A Talos node by the registry before any door opens, then the cluster's
# own label must agree with the registry's role (design 649827d1 Q1 gave
# the control planes their scope; review 9acafd9b F5 named both calls).
node_read_registry "$NODE"
node_require_talos "$NODE"
node_door
node_agree_cluster "$NODE"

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

# q <jq filter> — one value off the judged record ($WORK/judged.json).
q() { jq -r "$1" "$WORK/judged.json"; }

# nodefs_used — the kubelet's nodefs usedBytes for $NODE, or `unread`.
nodefs_used() {
    local b
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if $K get --raw "/api/v1/nodes/$NODE/proxy/stats/summary" --request-timeout=20s > "$WORK/summary.json" 2> /dev/null \
        && b="$(jq -r '.node.fs.usedBytes // empty | tostring' "$WORK/summary.json" 2> /dev/null)" \
        && [[ "$b" =~ ^[0-9]+$ ]]; then
        echo "$b bytes"
    else
        echo unread
    fi
}

# cp_list — read the cluster's control-plane Nodes into $WORK/cps, one
# `<name> Ready=<status>` line each, sorted; on a read or parse that could
# not look, return 1 with the reason in $WORK/cps.why. Reads only.
cp_list() {
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if ! $K get nodes -l node-role.kubernetes.io/control-plane -o json --request-timeout=20s \
            > "$WORK/cps.json" 2> "$WORK/cps.err"; then
        echo "could not read the control-plane Nodes: $(tr '\n' ' ' < "$WORK/cps.err" | cut -c1-300)" > "$WORK/cps.why"
        return 1
    fi
    jq_doc_file "$WORK/cps.json" || { echo "the control-plane Nodes answered no document" > "$WORK/cps.why"; return 1; }
    jq -r '.items[] | "\(.metadata.name // "unnamed") Ready=\([(.status.conditions // [])[] | objects
            | select(.type == "Ready") | .status] | .[0] // "unreported")"' \
        "$WORK/cps.json" 2> "$WORK/cps.jq" | LC_ALL=C sort > "$WORK/cps" \
        || { echo "the control-plane Nodes would not parse: $(tr '\n' ' ' < "$WORK/cps.jq" | cut -c1-300)" > "$WORK/cps.why"; return 1; }
}

# control_plane_peers — on a control plane only (design 649827d1 Q1: never
# while another control-plane member is NotReady): read the cluster's
# control-plane Nodes and set CP_PEERS to each one's name and Ready,
# sorted, or refuse when any one, its own included, is not Ready=True. An
# unread or empty list is CANNOT ANSWER: no evidence is not a quorum. The
# list must name exactly the control planes the estate registry declares
# unretired (NODE_REGISTRY_CPS, cluster-node-lib.sh): a member whose Node
# is gone or has lost its label is ABSENT from the list, not NotReady in
# it, and judging the list alone signed "every control plane Ready" over a
# missing cp-2 (review 701b4e08 F1). Judged at the plan, again at the
# write's re-render, and once more just before the delete (F2), and
# CP_PEERS is signed, so a peer that changed since the signature changes
# the hash.
CP_PEERS=""
control_plane_peers() {
    [ "$NODE_ROLE" = talos-control-plane ] || return 0
    cp_list || unread "$(cat "$WORK/cps.why")"
    [ -s "$WORK/cps" ] || unread "the cluster lists no control-plane Node, though $NODE carries the label"
    grep -q "^$NODE Ready=" "$WORK/cps" \
        || unread "the cluster's control-plane list does not name $NODE ($(tr '\n' ';' < "$WORK/cps")), though its Node carries the label"
    local missing extra
    printf '%s\n' "$NODE_REGISTRY_CPS" | LC_ALL=C sort -u | sed '/^$/d' > "$WORK/cps.declared"
    awk '{print $1}' "$WORK/cps" | LC_ALL=C sort -u > "$WORK/cps.listed"
    missing="$(LC_ALL=C comm -23 "$WORK/cps.declared" "$WORK/cps.listed" | tr '\n' ' ' | sed 's/ $//')"
    extra="$(LC_ALL=C comm -13 "$WORK/cps.declared" "$WORK/cps.listed" | tr '\n' ' ' | sed 's/ $//')"
    [ -z "$missing" ] \
        || node_refuse "the estate registry declares control plane(s) the cluster does not list: $missing (listed: $(tr '\n' ';' < "$WORK/cps")) — a member whose Node is gone or unlabelled is not a Ready one, and design 649827d1 Q1 permits a removal on a control plane never while another control-plane member is NotReady. Nothing was deleted"
    [ -z "$extra" ] \
        || node_refuse "the cluster lists control plane(s) the estate registry does not declare: $extra (declared: $(tr '\n' ' ' < "$WORK/cps.declared")) — a disagreement on who the control planes are acts on nothing. Nothing was deleted"
    local down
    down="$(awk '$2 != "Ready=True"' "$WORK/cps" | tr '\n' ';')"
    [ -z "$down" ] \
        || node_refuse "a control plane is not Ready ($down) — design 649827d1 Q1 permits a removal on a control plane never while another control-plane member is NotReady, and this door asks it of $NODE as well. Nothing was deleted"
    CP_PEERS="$(tr '\n' ',' < "$WORK/cps" | sed 's/,$//; s/,/, /g')"
}

# --- the plan -----------------------------------------------------------------
render() {
    local uid
    control_plane_peers
    k_get orphan.json orphans.longhorn.io "$ORPHAN" -n "$LH"
    [ $? -eq 2 ] && node_refuse "Longhorn records no orphan $ORPHAN (orphans.longhorn.io $ORPHAN in $LH is NotFound) — nothing to remove, or it is already removed"
    [ "$(jq -r '.metadata.name // ""' "$WORK/orphan.json")" = "$ORPHAN" ] || unread "orphans.longhorn.io $ORPHAN did not read back as that orphan"
    [ "$(jq -r '.metadata.deletionTimestamp // ""' "$WORK/orphan.json")" = "" ] \
        || node_refuse "$ORPHAN is being deleted already (deletionTimestamp $(jq -r '.metadata.deletionTimestamp' "$WORK/orphan.json")) — read it again with node-disk-usage"
    jq_doc_file "$WORK/orphan.json" && jq -e '(.metadata.uid // "") != "" and (.metadata.resourceVersion // "") != ""' "$WORK/orphan.json" > /dev/null 2>&1 \
        || unread "$ORPHAN reads no metadata.uid or resourceVersion — its delete is bound to the object judged, and without both it cannot be"
    [ "$(jq -r '.spec.orphanType // ""' "$WORK/orphan.json")" = replica ] \
        || node_refuse "$ORPHAN is of type '$(jq -r '.spec.orphanType // "unreported"' "$WORK/orphan.json")', not replica — this verb removes only replica data no replica owns"
    DATA="$(jq -r '.spec.parameters.DataName // ""' "$WORK/orphan.json")"
    [[ "$DATA" =~ $DATA_RE ]] \
        || node_refuse "$ORPHAN names data '$DATA', not a replica directory pvc-<uuid>-<8 hex> — this verb removes only a directory of that shape"
    VOL="${DATA%-*}"
    local on
    on="$(jq -r '.spec.nodeID // ""' "$WORK/orphan.json")"
    [ "$on" = "$NODE" ] \
        || node_refuse "$ORPHAN is recorded on node '${on:-unreported}', not $NODE — the node named must be the orphan's own spec.nodeID"

    k_get lh.json nodes.longhorn.io "$NODE" -n "$LH"
    [ $? -eq 2 ] && node_refuse "Longhorn runs no node $NODE (nodes.longhorn.io $NODE in $LH is NotFound) — no controller there would delete the data"
    k_get vol.json volumes.longhorn.io "$VOL" -n "$LH"
    [ $? -eq 2 ] && node_refuse "$ORPHAN's data $DATA belongs to volume $VOL, which Longhorn does not list — this verb removes only a copy of a volume that is whole without it"
    k_get replicas.json replicas.longhorn.io -n "$LH"
    [ $? -eq 2 ] && unread "replicas.longhorn.io answered NotFound"
    k_get version.json settings.longhorn.io current-longhorn-version -n "$LH"
    [ $? -eq 2 ] && unread "Longhorn's setting current-longhorn-version is NotFound"

    # One judgement, every conjunct named: the first that fails is the
    # refusal, and the record that passes is what the plan prints.
    jq -n --arg n "$NODE" --arg d "$DATA" --arg v "$VOL" --arg sup "$SUPPORTED_LONGHORN" \
        --slurpfile o "$WORK/orphan.json" --slurpfile lh "$WORK/lh.json" --slurpfile vol "$WORK/vol.json" \
        --slurpfile reps "$WORK/replicas.json" --slurpfile ver "$WORK/version.json" "$LONGHORN_LEDGER_JQ"'
        def norm: (. // "" | sub("/+$"; ""));
        def cond($t): [(.status.conditions // [])[] | objects | select(.type == $t) | .status][0] // "unreported";
        $o[0] as $O | $lh[0] as $L | $vol[0] as $V
        | ($O.spec.parameters // {}) as $p
        | [$L.status.diskStatus // {} | to_entries[] | select((.value.diskUUID // "") == ($p.DiskUUID // "-"))] as $disk
        | [$reps[0].items[] | select((.spec.nodeID // "") == $n)] as $here
        | [$reps[0].items[] | select((.spec.volumeName // "") == $v and lh_healthy
              and (.spec.dataDirectoryName // "") != "" and .spec.dataDirectoryName != $d)] as $keep
        | ($V.spec.numberOfReplicas // null) as $want
        | { owner: ($O.status.ownerID // ""),
            cleanable: ($O | cond("DataCleanable")), error: ($O | cond("Error")),
            ready: ($L | cond("Ready")),
            disk: ($disk[0].key // ""), disk_uuid: ($p.DiskUUID // ""),
            disk_path: ($p.DiskPath | norm),
            spec_path: (if $disk == [] then "" else ($L.spec.disks[$disk[0].key].path | norm) end),
            owned: [$reps[0].items[] | select((.spec.dataDirectoryName // "") == $d)
                    | "\(.metadata.name) on \(.spec.nodeID // "no node")"],
            nameless: [$here[] | select((.spec.dataDirectoryName // "") == "") | .metadata.name],
            state: ($V.status.state // ""), robustness: ($V.status.robustness // ""),
            want: $want,
            keep: [$keep[] | "\(.metadata.name) on \(.spec.nodeID) (\(.spec.dataDirectoryName // ""))"] | sort,
            version: ($ver[0].value // "") }
        | .why = (if .owner != $n then "its controller owner is \(if .owner == "" then "unreported" else .owner end), not \($n) — Longhorn removes the object and leaves the data when the owner is not the orphan node"
            elif .cleanable != "True" then "DataCleanable reads \(.cleanable), not True — Longhorn would remove the object and leave the data on the disk"
            elif .error == "True" then "Error reads True — the controller reports a fault for it"
            elif .ready != "True" then "Longhorn node \($n) reads Ready=\(.ready) — the owner manager runs the finalizer that deletes the data"
            elif .disk_uuid == "" then "it names no DiskUUID — the disk its data is on is unknown"
            elif .disk == "" then "its DiskUUID \(if .disk_uuid == "" then "(none)" else .disk_uuid end) is no disk Longhorn reports on \($n) — no controller would delete data on a disk it no longer records"
            elif .spec_path != .disk_path then "its DiskPath \(.disk_path) is not the path of disk \(.disk) (\(.spec_path))"
            elif .owned != [] then "replica(s) \(.owned | join(", ")) name \($d) as their data directory — it is in use"
            elif .nameless != [] then "replica(s) \(.nameless | join(", ")) on \($n) name no data directory, so whether one is \($d) is unknown"
            elif .state != "attached" then "volume \($v) reads state \(if .state == "" then "unreported" else .state end), not attached — Longhorn judges no robustness for it"
            elif .robustness != "healthy" then "volume \($v) reads robustness \(if .robustness == "" then "unreported" else .robustness end), not healthy"
            elif (.want | type) != "number" then "volume \($v) reports no spec.numberOfReplicas, so whole is unknown"
            elif .want < 1 then "volume \($v) wants \(.want) replica(s) — a count below one is no wholeness to keep"
            elif (.keep | length) < .want then "volume \($v) has \(.keep | length) of \(.want) wanted replica(s) healthy apart from this directory — it is not whole without it"
            elif .version != $sup then "Longhorn reads current-longhorn-version \(if .version == "" then "(none)" else .version end), not \($sup), the version whose orphan controller this verb was read against"
            else "" end)' > "$WORK/judged.json" 2> "$WORK/judged.err" \
        || unread "the orphan, Longhorn node $NODE, volume $VOL or its replicas would not parse: $(tr '\n' ' ' < "$WORK/judged.err" | cut -c1-300)"
    [ -z "$(q .why)" ] || node_refuse "$ORPHAN on $NODE: $(q .why); nothing was deleted"

    uid="$(jq -r '.metadata.uid // "none"' "$WORK/node.json")"
    {
        echo "plan: remove-longhorn-orphan"
        echo "orphan: $ORPHAN (uid $(jq -r .metadata.uid "$WORK/orphan.json")), type replica"
        echo "node: $NODE"
        echo "address: $NODE_ADDRESS"
        echo "estate role: $NODE_ROLE"
        echo "kubernetes node uid: $uid"
        if [ -n "$CP_PEERS" ]; then
            echo "control planes: $CP_PEERS — exactly the control planes the estate registry declares, every one listed and Ready, as design 649827d1 Q1 requires of a removal on one"
        fi
        echo "disk: $(q .disk) (diskUUID $(q .disk_uuid)) at $(q .disk_path)"
        echo "data: $DATA — no replica in the cluster names it as its data directory, and none on $NODE names no directory"
        echo "controller: owner $NODE, DataCleanable True, Error not True, Longhorn node $NODE Ready=True, Longhorn $SUPPORTED_LONGHORN"
        echo "volume: $VOL attached, robustness healthy, $(q '.keep | length') of $(q .want) wanted replica(s) healthy apart from this directory:"
        q '.keep[] | "  replica \(.)"'
        echo "command: kubectl delete --raw /apis/longhorn.io/v1beta2/namespaces/$LH/orphans/$ORPHAN, its DeleteOptions preconditioned on the uid above and the resourceVersion the write's own re-read lists — so an orphan replaced or written since is refused by the server, never deleted by name. The owner's orphan controller then deletes $DATA under $(q .disk_path) on its finalizer; this run touches no file."
        echo "read-back: until $ORPHAN is NotFound, then after the settle not recorded again under the same name (a directory the controller failed to delete comes back as it), then $VOL still attached and healthy with its wanted count."
    } > "$WORK/plan"
}

render
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"
BEFORE="$(nodefs_used)"
echo "$ME: live figures, not signed: resourceVersion $(jq -r .metadata.resourceVersion "$WORK/orphan.json"), nodefs used on $NODE $BEFORE" >&2

if [ "$PLAN" -eq 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write --------------------------------------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    node_refuse "today's plan for $ORPHAN on $NODE (above) hashes to $HASH, not the approved plan $APPROVED — the orphan, its node, its volume or the replicas keeping it whole moved since the plan was signed (or this plan already ran). Nothing was deleted; render and approve it again"
fi
cat "$WORK/plan"
echo
echo "$ME: plan $APPROVED still holds — deleting orphan $ORPHAN on $NODE (data $DATA, volume $VOL)"

jq -c '{apiVersion: "v1", kind: "DeleteOptions",
        preconditions: {uid: .metadata.uid, resourceVersion: .metadata.resourceVersion}}' \
    "$WORK/orphan.json" > "$WORK/delete-options.json" 2> "$WORK/delete.err" \
    || node_fail "could not compose the delete's preconditions — nothing was deleted"
UID_SIGNED="$(jq -r .metadata.uid "$WORK/orphan.json")"
# The control planes once more, just before the delete (review 701b4e08
# F2): the re-render read them first and five Longhorn reads and the
# kubelet's followed, up to about 170 s at their timeouts, so a peer that
# went NotReady in between is caught here, refused, and nothing deleted.
if [ -n "$CP_PEERS" ]; then
    CP_SIGNED="$CP_PEERS"
    control_plane_peers
    [ "$CP_PEERS" = "$CP_SIGNED" ] \
        || node_refuse "the control planes read just before the delete ($CP_PEERS) are not the ones the approved plan signed ($CP_SIGNED). Nothing was deleted; render and approve it again"
fi
KI="$(ops_kubectl --stdin)"
# shellcheck disable=SC2086 # KI is one line the door prints to be word-split
if ! $KI delete --raw "/apis/longhorn.io/v1beta2/namespaces/$LH/orphans/$ORPHAN" -f - --request-timeout=20s \
        < "$WORK/delete-options.json" > "$WORK/delete.out" 2> "$WORK/delete.err"; then
    sed 's/^/    /' "$WORK/delete.err" >&2
    node_fail "the delete of $ORPHAN, preconditioned on the uid and resourceVersion its last read listed, did not succeed (its words above): a precondition the server refused means $ORPHAN is NOT deleted, and any other failure leaves the delete's effect unread — read it again with plan-a-longhorn-orphan-removal $NODE $ORPHAN before anything else"
fi
UNREAD_SAYS="the delete of $ORPHAN was accepted, and its effect is unread"
echo "$ME: the API accepted the delete of $ORPHAN — reading it back (up to ${WAIT_S}s until it is NotFound, then ${SETTLE_S}s for Longhorn to record the directory again if its controller did not delete it)"

# orphan_now — `gone`, `same` (the uid deleted, finalizer pending),
# `again <uid>` (the same name recorded anew) or `unread: <words>`.
orphan_now() {
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if $K get orphans.longhorn.io "$ORPHAN" -n "$LH" -o json --request-timeout=20s > "$WORK/now.json" 2> "$WORK/now.err"; then
        local u
        u="$(jq -r '.metadata.uid // ""' "$WORK/now.json" 2> /dev/null)" || { echo "unread: it would not parse"; return; }
        if [ "$u" = "$UID_SIGNED" ]; then echo same; else echo "again ${u:-none}"; fi
    elif grep -q NotFound "$WORK/now.err"; then
        echo gone
    else
        echo "unread: $(tr '\n' ' ' < "$WORK/now.err" | cut -c1-200)"
    fi
}

start="$(date -u +%s)"
while :; do
    said="$(orphan_now)"
    case "$said" in gone | again*) break ;; esac
    elapsed=$(($(date -u +%s) - start))
    [ "$elapsed" -ge "$WAIT_S" ] \
        && node_fail "the API accepted the delete of $ORPHAN, and after ${elapsed}s it is NOT proven: the orphan still reads ($said) — its finalizer, the owner's orphan controller on $NODE, has not finished. Read it with node-disk-usage $NODE"
    sleep "$POLL_S"
done
if [ "$said" = gone ]; then
    sleep "$SETTLE_S"
    said="$(orphan_now)"
fi
case "$said" in
    gone) ;;
    again*) node_fail "the API accepted the delete of $ORPHAN, and Longhorn has recorded it again under a new uid (${said#again }) — the controller did not delete $DATA, so the data is NOT proven removed. Read it with node-disk-usage $NODE" ;;
    *) node_fail "the API accepted the delete of $ORPHAN and it went, and after the ${SETTLE_S}s settle its read is not NotFound ($said) — the removal is NOT proven. Read it with node-disk-usage $NODE" ;;
esac

# The volume, which the plan judged whole without this directory.
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K get volumes.longhorn.io "$VOL" -n "$LH" -o json --request-timeout=20s > "$WORK/vol-after.json" 2> "$WORK/vol-after.err" \
    || ! jq_doc_file "$WORK/vol-after.json"; then
    node_fail "$ORPHAN is gone, and volume $VOL did not read back ($(tr '\n' ' ' < "$WORK/vol-after.err" | cut -c1-200)) — the removal is NOT proven to have left it whole. Read it with node-disk-usage $NODE"
fi
vol_said="$(jq -r '"\(.status.state // "unreported") \(.status.robustness // "unreported")"' "$WORK/vol-after.json")"
[ "$vol_said" = "attached healthy" ] \
    || node_fail "$ORPHAN is gone, and volume $VOL now reads state and robustness '$vol_said', not attached healthy — the removal is NOT proven to have left it whole. Read it with node-disk-usage $NODE"

elapsed=$(($(date -u +%s) - start))
# On a control plane, every control plane's Ready after the settle (review
# 701b4e08 F4): Longhorn has just removed a directory of unmeasured size
# from the disk etcd writes to. Evidence beside the effect, never its
# proof, and an unread list is said, never read as Ready.
if [ -n "$CP_PEERS" ]; then
    if cp_list; then
        echo "$ME: control planes after the delete: $(tr '\n' ',' < "$WORK/cps" | sed 's/,$//; s/,/, /g') — evidence beside the removal, never its proof"
    else
        echo "$ME: control planes after the delete: unread ($(cat "$WORK/cps.why")) — evidence beside the removal, never its proof"
    fi
fi
echo "$ME: nodefs used on $NODE: $BEFORE before the delete, $(nodefs_used) after — the kubelet's cached summary, evidence beside the removal and never its proof; the orphan's bytes were never measured"
echo "$ME: $ORPHAN on $NODE removed — read back: NotFound, not recorded again after a ${SETTLE_S}s settle, and volume $VOL attached and healthy (after ${elapsed}s)"
exit 0
