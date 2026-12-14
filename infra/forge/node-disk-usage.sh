#!/usr/bin/env bash
# node-disk-usage.sh — READ-ONLY: what occupies one cluster node's disk,
# named. The ops verb `node-disk-usage`.
#
#   node-disk-usage.sh <node>
#
# WHY IT EXISTS (backlog ebcddea5, 2026-10-09). The estate alarm
# disk_tight:w-2 fired for the second time in three days: w-2's /var fell
# from 73 GiB free to 31 GiB in 59 hours, against a 39 GiB floor. The
# measure step (agent-run 34723794) could read THAT the disk was filling —
# the talos-nodefs series, Longhorn's disk sums — and not WHAT filled it,
# because no door named what occupies a node's disk: node-status lists
# only volumes whose ONLY replica is on the node, plan-a-node-shutdown
# refuses an uncordoned node, the replica plan verbs need a volume name
# already known, and disk-report serves the forge and boss-gcp, not
# cluster nodes. Both alarms on w-2 were answered by moving a replica
# without knowing the grower. This verb is the read that names it, so a
# remedy can be chosen from a measurement.
#
# WHAT IT PRINTS (stdout, sorted, no clock — two reads of one state are
# byte-identical):
#   * the node: its estate role and address;
#   * the kubelet's own filesystem figures, from the node's /stats/summary:
#     nodefs (the kubelet's /var), imagefs, and containerfs when the
#     runtime reports a separate one;
#   * every pod on the node by ephemeral storage, largest first, split into
#     container writable layers, logs and local volumes (a volume with a
#     claim is not ephemeral storage and is not counted). Unreported bytes
#     stay unknown, and a pod total with incomplete inputs says so;
#   * imagefs split in two from the same summary (backlog 7aeae95b): the
#     writable layers of running containers, and the rest of containerd's
#     snapshots as one figure it cannot divide further;
#   * the kubelet's eviction thresholds for the disk signals, from the
#     node's /configz (alarm 54f5840a): hard and soft, each bytes threshold
#     beside the summary's available bytes and the headroom between them,
#     and the image garbage collection thresholds;
#   * the node's largest images, as the Node object lists them. Entries
#     without a size follow the known sizes;
#   * every Longhorn replica whose spec.nodeID is the node, sorted by the
#     volume's actual-size estimate (status.actualSize), with its volume,
#     claim, provisioned size, disk and health. The summary counts distinct
#     volumes and reports unknown estimates. The node's Longhorn disks give
#     their maximum, reserved, scheduled and available bytes;
#   * every Longhorn orphan whose spec.nodeID is the node (backlog
#     7aeae95b): type, disk joined by UUID, the disk name and path the
#     orphan itself reports, data name, uid, deletion — named, never
#     sized, because an Orphan object carries no size — and who owns its
#     data: whether a replica on the node names its data directory, and
#     whether its name begins with a listed volume's, counted by ownership
#     (run cba4427e: the reclaim design asks both before any candidate,
#     and this read already holds the two lists that answer them). The list's
#     resourceVersion goes to stderr: it is the cluster's revision, not
#     this node's state, and would break the promise above;
#   * under them, what each orphan's removal would rest on (run 7be90bbf):
#     the owner and conditions its controller reports, and the state of the
#     volume its data name begins with and that volume's healthy replicas
#     apart from this directory. Those move with the volume, wherever its
#     other replicas are;
#   * the nodefs arithmetic (backlog 7aeae95b): nodefs used, less what the
#     sections above place on that filesystem, and what is left
#     unexplained — approximate, unknown when a figure is unknown, and
#     never an exact remainder.
#
# THE BOUND. The node is one DNS label the estate registry declares, not
# retired, with a talos-* role — a control plane may be READ, as
# node-status reads one. Every call is a `kubectl get` through the forge's
# ops_kubectl door (the admin kubeconfig the forge already holds); nothing
# is written. The summary and /configz are `get --raw` of the node's proxy
# path, each a GET: no grant is added to any in-cluster token (the
# observer's nodes/proxy grant was removed by backlog eeac3d56 and stays
# removed).
#
# NO EVIDENCE IS NOT A PASS. A section whose read could not look prints
# CANNOT ANSWER with kubectl's words, the other sections still print, and
# the run exits 1 — a summary or Longhorn read that failed must never
# render as a node with nothing on it. Exit 78 is a refusal (the request
# was wrong); exit 0 means every section was read.
set -uo pipefail

ME=node-disk-usage
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/forge/cluster-node-lib.sh
. "$HERE/cluster-node-lib.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

[ $# -eq 1 ] || node_refuse "usage: node-disk-usage.sh <node> — the node and nothing else"
NODE="$1"
node_check_id "$NODE"
command -v jq >/dev/null 2>&1 || node_fail "jq is not on PATH — the registry cannot be read"

WORK="$(mktemp -d)" || node_fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

node_read_registry "$NODE"
case "$NODE_ROLE" in
    talos-*) ;;
    *) node_refuse "the estate registry says $NODE is a ${NODE_ROLE:-node with no role}, not a Talos node — it is not a node of the cluster" ;;
esac
node_door
node_get "$NODE"

UNREAD=""
unread() {
    echo "CANNOT ANSWER — $*"
    UNREAD="${UNREAD:+$UNREAD; }$*"
}
LH=longhorn-system
# GiB to one decimal, as a string; a figure the source did not report says so.
GIB='def gib: if . == null then "unreported" else ((. * 10 / 1073741824 + 0.5) | floor) as $t | "\($t / 10 | floor).\($t % 10)" end;'
# The characters no value reported here may carry onto a line: C0, DEL, C1,
# the line and paragraph separators, and the bidi formatting marks.
UNSAFE='def unsafe: . < 32 or (. >= 127 and . <= 159) or . == 1564 or . == 8206 or . == 8207
    or (. >= 8232 and . <= 8238) or (. >= 8294 and . <= 8297);'
BYTE_COUNT='def byte_count: (numbers | select(. >= 0 and . <= 9223372036854775807 and floor == .)) // null;'
POD_BYTES="$BYTE_COUNT"'
    def pod_ephemeral: (try .["ephemeral-storage"].usedBytes catch null) | byte_count;
    def sum_bytes(f):
        if type != "array" then null
        else map((try f catch null) | byte_count)
            | if any(.[]; . == null) then null else add // 0 end
        end;
'

echo "node-disk-usage: $NODE — READ-ONLY; nothing is written"
echo "node: $NODE"
echo "estate role: $NODE_ROLE"
echo "address: $NODE_ADDRESS"

# --- the kubelet's figures ------------------------------------------------------
echo
fs_line="nodefs unread"
eph_line="pods unread"
# The eviction section below compares each threshold with the summary's
# own figures; until the summary reads back as this node's, it holds null.
echo null > "$WORK/summary-read.json"
SUMMARY="/api/v1/nodes/$NODE/proxy/stats/summary"
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K get --raw "$SUMMARY" --request-timeout=30s > "$WORK/summary.json" 2> "$WORK/summary.err"; then
    echo "== filesystems (the kubelet's /stats/summary) (unread) =="
    unread "$SUMMARY: $(tr '\n' ' ' < "$WORK/summary.err")"
elif ! jq_doc_file "$WORK/summary.json" \
        || ! jq -e --arg n "$NODE" '.node.nodeName == $n and (.pods | type == "array")' "$WORK/summary.json" >/dev/null 2>&1; then
    echo "== filesystems (the kubelet's /stats/summary) (unread) =="
    unread "$SUMMARY did not read back as $NODE's summary (its first 200 bytes: '$(head -c 200 "$WORK/summary.json" | tr '\n' ' ')')"
else
    cp "$WORK/summary.json" "$WORK/summary-read.json"
    echo "== filesystems (the kubelet's /stats/summary) =="
    jq -r "$GIB"'
        def fs($name): if . == null then empty
            else "\($name): capacity \(.capacityBytes | gib) GiB, used \(.usedBytes | gib) GiB, available \(.availableBytes | gib) GiB" end;
        (.node.fs | fs("nodefs")), (.node.runtime.imageFs | fs("imagefs")), (.node.runtime.containerFs | fs("containerfs"))' \
        "$WORK/summary.json"
    fs_line="$(jq -r "$GIB"'.node.fs as $f | .node.runtime.imageFs as $i
        | "nodefs used \($f.usedBytes | gib) of \($f.capacityBytes | gib) GiB (\($f.availableBytes | gib) available); imagefs used \($i.usedBytes | gib) GiB"' \
        "$WORK/summary.json")"

    echo
    # Ephemeral storage is the kubelet's own sum; the split beside it is
    # read from the same answer — a volume with a pvcRef is a claim, not
    # local storage.
    jq -r --arg n "$NODE" "$GIB$POD_BYTES"'
        [.pods[]
         | { ref: "\(.podRef.namespace)/\(.podRef.name)",
             eph: pod_ephemeral,
             rootfs: (.containers | sum_bytes(.rootfs.usedBytes)),
             logs: (.containers | sum_bytes(.logs.usedBytes)),
             local: (.volume
                 | if type == "array" then
                       map(select(if type == "object" then .pvcRef == null else true end))
                       | sum_bytes(.usedBytes)
                   else null end) }]
        | sort_by(if .eph == null then [1, .ref] else [0, -.eph, .ref] end)
        | "== pods on \($n) by ephemeral storage (\(length)) ==",
          (if length == 0 then "none" else .[]
           | "pod \(.ref): ephemeral \(.eph | gib) GiB (container rootfs \(.rootfs | gib) GiB, logs \(.logs | gib) GiB, local volumes \(.local | gib) GiB)" end)' \
        "$WORK/summary.json"

    # imagefs, split (backlog 7aeae95b, run fbba5623, 2026-12-12). The read
    # of w-1 at 00:08Z (ops 5bec1825) printed imagefs used 160.3 GiB beside
    # sixteen listed images of about 5 GiB, and its reader called some 120
    # GiB of runtime storage unnamed by subtracting one from the other. They
    # are different storage. containerd's CRI answers ImageFsInfo as the sum
    # of its snapshots, and each running container's writable layer — the
    # rootfs the kubelet reports per container, which keeps only running
    # containers — is one of those snapshots. The Node's image sizes are the
    # images' compressed content, which no snapshot holds. So the one split
    # this answer proves is snapshots a running container writes against
    # the rest; the rest stays one figure, because unpacked image layers,
    # exited containers' layers and snapshots nothing references cannot be
    # told apart here. The kubelet serialises a pod with no running
    # container as "containers": null, counted as none; any other non-list,
    # or an unreported layer, leaves the split unknown, never zero.
    echo
    jq -r --arg n "$NODE" "$GIB$BYTE_COUNT"'
        def counted: if . == null then [] elif type == "array" then . else null end;
        ((try .node.runtime.imageFs.usedBytes catch null) | byte_count) as $used
        | [.pods[] | (try .containers catch "unreadable") | counted] as $lists
        | ([$lists[] | select(. == null)] | length) as $uncountable
        | [$lists[] | arrays | .[] | ((try .rootfs.usedBytes catch null) | byte_count)] as $layers
        | ($layers | length) as $total
        | ([$layers[] | select(. == null)] | length) as $unknown
        | ([$layers[] | numbers] | add // 0) as $sum
        | "== imagefs on \($n), split (the same summary) ==",
          if $used == null then "unavailable: the summary reports no imagefs used bytes"
          else
            "imagefs used \($used | gib) GiB: containerd answers this as the sum of its snapshots",
            (if $uncountable > 0 then
                 "writable layers of running containers: unknown (\($uncountable) pod(s) report containers that are not a list)"
             elif $unknown > 0 then
                 "writable layers of running containers: unknown (\($unknown) of \($total) running container(s) report no writable-layer size)"
             else
                 "writable layers of running containers: \($sum | gib) GiB, in \($total) running container(s), each counted on the line of its pod above"
             end),
            (if $uncountable > 0 or $unknown > 0 then
                 "the rest: unknown, because a writable layer above is unknown"
             elif $sum > $used then
                 "the rest: cannot split — the writable layers of running containers (\($sum | gib) GiB) exceed imagefs used (\($used | gib) GiB), so the two figures do not describe one set of snapshots"
             else
                 "the rest: \($used - $sum | gib) GiB, in snapshots no running container writes — unpacked image layers, the writable layers of exited containers, and snapshots nothing references; this read cannot tell them apart"
             end),
            "the image sizes the Node lists are compressed content, not imagefs bytes, so none is subtracted here"
          end' "$WORK/summary.json" \
        || unread "the imagefs split could not be rendered from $SUMMARY"
    eph_line="$(jq -r "$GIB$POD_BYTES"'
        [.pods[] | pod_ephemeral] as $sizes
        | ($sizes | length) as $total
        | ([$sizes[] | numbers] | length) as $reported
        | if $reported < $total then
              "\($total) pod(s), ephemeral usage incomplete (\($reported) of \($total) reported)"
          else "\($total) pod(s) use \($sizes | add // 0 | gib) GiB ephemeral"
          end' "$WORK/summary.json")"
fi

# --- the kubelet's eviction thresholds ------------------------------------------
# WHY (backlog 7aeae95b, alarm 54f5840a, 2026-12-12). The alarm on w-1
# said DiskPressure was about 5 GiB away "on kubelet defaults", because no
# door read the thresholds the kubelet actually runs with: this read took
# the kubelet's /stats/summary and never its /configz, one proxy path over.
# The read is the same kind as the summary's — a fixed GET of the node's
# proxy path with the admin kubeconfig the forge already holds, no grant to
# any in-cluster token — and the answer is the configuration the kubelet
# runs with, defaults applied, under `kubeletconfig`. It carries no node
# name; the proxy path names the node, as it does for the summary.
#
# Only the disk signals are named, one fixed line each, so a signal the
# map does not hold says so rather than vanishing. Each bytes threshold is
# compared with the summary's own available bytes for that filesystem —
# the figure the kubelet compares it with — and a percentage is taken of
# the summary's capacity, so headroom is printed only when the summary read
# back as this node's. The kubelet serialises an empty map by omitting it,
# so an absent map is none set. A value that is not a percentage or a byte
# quantity, a grace period that is not a duration, or an image garbage
# collection threshold that is not a whole percentage, is never printed —
# these are free text — and leaves the run not clean: a threshold this read
# cannot read is a question it did not answer. Each guard anchors with \z,
# because jq's $ also matches before a final newline (review 655346df).
#
# The kubelet sets DiskPressure when any threshold is crossed, hard or
# soft, whatever its grace period; only eviction waits for a soft one's
# grace period (Kubernetes, Node-pressure Eviction, "Node conditions"). The
# closing line says so, because a soft row BELOW its threshold means
# DiskPressure is already set (review 655346df, F2).
echo
CONFIGZ="/api/v1/nodes/$NODE/proxy/configz"
EVICTION_DEFS="$GIB$BYTE_COUNT"'
    def signals: ["nodefs.available", "nodefs.inodesFree", "imagefs.available", "imagefs.inodesFree",
        "containerfs.available", "containerfs.inodesFree"];
    def value_ok: type == "string"
        and (test("^[0-9]{1,15}(\\.[0-9]{1,6})?%\\z") or test("^[0-9]{1,15}(\\.[0-9]{1,6})?(Ki|Mi|Gi|Ti|Pi|Ei|k|M|G|T|P|E)?\\z"));
    def grace_ok: type == "string" and test("^([0-9]{1,9}(\\.[0-9]{1,9})?(ns|us|ms|s|m|h)){1,6}\\z");
    def gc_pct_ok: . == null or (type == "number" and . >= 0 and . <= 100 and floor == .);
    def a_map: if . == null then {} elif type == "object" then . else error("an eviction field is not a map") end;
    def unrecognised($map; $grace):
        [signals[] as $sig | $map[$sig] | select(. != null and (value_ok | not))]
        + (if $grace == null then []
           else [signals[] as $sig | select($map[$sig] != null) | $grace[$sig] | select(. != null and (grace_ok | not))] end);
'
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K get --raw "$CONFIGZ" --request-timeout=20s > "$WORK/configz.json" 2> "$WORK/configz.err"; then
    echo "== kubelet eviction thresholds on $NODE (unread) =="
    unread "$CONFIGZ: $(tr '\n' ' ' < "$WORK/configz.err")"
# The body is not echoed: it is the kubelet's free text, and a refusal
# names the read, not what came back.
elif ! jq_doc_file "$WORK/configz.json" \
        || ! jq -e '.kubeletconfig | type == "object"' "$WORK/configz.json" >/dev/null 2>&1; then
    echo "== kubelet eviction thresholds on $NODE (unread) =="
    unread "$CONFIGZ did not read back as a kubelet configuration (an object under kubeletconfig)"
elif ! jq -r --arg n "$NODE" --slurpfile s "$WORK/summary-read.json" "$EVICTION_DEFS"'
        $s[0] as $S
        | def fs($f): if $f == "nodefs" then $S.node.fs elif $f == "imagefs" then $S.node.runtime.imageFs
            else $S.node.runtime.containerFs end;
          def units: {"": 1, "Ki": 1024, "Mi": 1048576, "Gi": 1073741824, "Ti": 1099511627776,
            "Pi": 1125899906842624, "Ei": 1152921504606846976, "k": 1000, "M": 1000000, "G": 1000000000,
            "T": 1000000000000, "P": 1000000000000000, "E": 1000000000000000000};
          def headroom($sig; $v):
            ($sig | split(".")) as [$f, $what]
            | if $what != "available" then ""
              elif $S == null then "; headroom unknown: the summary was not read"
              else (fs($f) | if type == "object" then . else {} end) as $fs
                | ($fs.capacityBytes | byte_count) as $cap
                | ($fs.availableBytes | byte_count) as $avail
                | ($v | endswith("%")) as $pct
                | (if $pct then (if $cap == null then null else $cap * ($v | rtrimstr("%") | tonumber) / 100 end)
                   else ($v | capture("^(?<n>[0-9.]+)(?<u>[A-Za-z]*)\\z")) as $m | ($m.n | tonumber) * units[$m.u] end) as $t
                | (if $pct then " = \($t | gib) GiB of \($f) capacity \($cap | gib) GiB" else " = \($t | gib) GiB" end) as $at
                | if $t == null then "; headroom unknown: the summary reports no \($f) capacity"
                  elif $avail == null then "\($at); headroom unknown: the summary reports no \($f) available bytes"
                  elif $avail >= $t then "\($at); \($f) available \($avail | gib) GiB, \($avail - $t | gib) GiB above it"
                  else "\($at); \($f) available \($avail | gib) GiB, \($t - $avail | gib) GiB BELOW it" end
              end;
          def rows($kind; $map; $grace):
            if ($map | length) == 0 then "\($kind): none in the configz map (the kubelet omits an empty map)"
            else
              (signals[] as $sig | $map[$sig] as $v
               | if $v == null then "\($kind) \($sig): not set in the configz map"
                 elif ($v | value_ok | not) then "\($kind) \($sig): unrecognised value, not printed"
                 else "\($kind) \($sig): \($v)\(headroom($sig; $v))\(
                     if $grace == null then ""
                     else $grace[$sig] as $g
                       | if $g == null then "; grace period unreported"
                         elif ($g | grace_ok) then "; grace period \($g)"
                         else "; grace period unrecognised, not printed" end
                     end)" end),
              ([$map | keys[] | select(. as $k | signals | any(. == $k) | not)] as $other
               | [$other[] | select(test("^[A-Za-z][A-Za-z0-9.]{0,63}\\z"))] as $named
               | if $other == [] then empty
                 else "\($kind), not disk signals: \($named | join(" "))\(
                     if ($other | length) > ($named | length) then " and \(($other | length) - ($named | length)) unnamed" else "" end)"
                 end)
            end;
        .kubeletconfig as $k
        | ($k.evictionHard | a_map) as $hard
        | ($k.evictionSoft | a_map) as $soft
        | ($k.evictionSoftGracePeriod | a_map) as $grace
        | $k.imageGCHighThresholdPercent as $hi
        | $k.imageGCLowThresholdPercent as $lo
        | "== kubelet eviction thresholds on \($n) (the kubelet'"'"'s /configz) ==",
          rows("hard"; $hard; null),
          rows("soft"; $soft; $grace),
          (if ($hi | gc_pct_ok | not) or ($lo | gc_pct_ok | not)
             then "image garbage collection: unrecognised threshold, not printed"
           elif $hi == null or $lo == null then "image garbage collection: thresholds unreported"
           else "image garbage collection: starts at \($hi)% of imagefs used, frees down to \($lo)%" end),
          "any threshold crossed, hard or soft, sets DiskPressure at once whatever its grace period; a hard one evicts at once, a soft one only after its grace period"' \
        "$WORK/configz.json" > "$WORK/configz.out" 2> "$WORK/configz.jq"; then
    echo "== kubelet eviction thresholds on $NODE (unread) =="
    unread "the kubelet's eviction thresholds could not be rendered from $CONFIGZ: $(tr '\n' ' ' < "$WORK/configz.jq")"
else
    cat "$WORK/configz.out"
    if ! { jq_doc_file "$WORK/configz.json" && jq -e "$EVICTION_DEFS"'.kubeletconfig as $k
            | (unrecognised($k.evictionHard | a_map; null)
               + unrecognised($k.evictionSoft | a_map; $k.evictionSoftGracePeriod | a_map)) == []' \
            "$WORK/configz.json" >/dev/null 2>&1; }; then
        unread "the kubelet's /configz carries an eviction value this read does not recognise, so it is not printed"
    fi
    # A garbage collection threshold the kubelet reported but this read
    # cannot read is not "unreported": absent is unreported, present and
    # unreadable is a question not answered (review 655346df, F3).
    if ! { jq_doc_file "$WORK/configz.json" && jq -e "$EVICTION_DEFS"'.kubeletconfig
            | (.imageGCHighThresholdPercent | gc_pct_ok) and (.imageGCLowThresholdPercent | gc_pct_ok)' \
            "$WORK/configz.json" >/dev/null 2>&1; }; then
        unread "the kubelet's /configz carries an image garbage collection threshold that is not a whole percentage, so it is not printed"
    fi
fi

# --- images -------------------------------------------------------------------
echo
# The Node lists its images largest first (the kubelet caps the list, 50
# by default); the ten largest are named, by a tag where one is listed.
jq -r --arg n "$NODE" "$GIB$BYTE_COUNT"'
    [(.status.images // [])[]
     | { name: (([.names[]? | select(contains("@") | not)] | .[0]) // (.names[0]? // "unnamed")),
         size: (.sizeBytes | byte_count) }]
    | sort_by(if .size == null then [1, .name] else [0, -.size, .name] end) as $all
    | "== images on \($n) by size (the \([$all | length, 10] | min) largest of \($all | length) the Node lists) ==",
      (if $all == [] then "none" else $all[:10][] | "image \(.name): \(.size | gib) GiB" end)' \
    "$WORK/node.json"

# --- Longhorn -----------------------------------------------------------------
echo
rep_line="longhorn replicas unread"
# What the orphan section below joins each orphan's data directory to;
# until both lists read back, every join says why it could not be made.
echo '{"unjoined":"replicas.longhorn.io and volumes.longhorn.io were not read"}' > "$WORK/owners.json"
# What the nodefs arithmetic subtracts; until the rows read back, null.
echo null > "$WORK/replicas-read.json"
# shellcheck disable=SC2086
if ! $K get replicas.longhorn.io -n "$LH" -o json --request-timeout=30s > "$WORK/replicas.json" 2> "$WORK/replicas.err"; then
    echo "== longhorn replicas on $NODE (unread) =="
    unread "replicas.longhorn.io: $(tr '\n' ' ' < "$WORK/replicas.err")"
# shellcheck disable=SC2086
elif ! $K get volumes.longhorn.io -n "$LH" -o json --request-timeout=30s > "$WORK/volumes.json" 2> "$WORK/volumes.err"; then
    echo "== longhorn replicas on $NODE (unread) =="
    unread "volumes.longhorn.io: $(tr '\n' ' ' < "$WORK/volumes.err")"
elif ! { jq_doc_file "$WORK/replicas.json" && jq_doc_file "$WORK/volumes.json" \
        && jq -e '.items | type == "array"' "$WORK/replicas.json" >/dev/null 2>&1 \
        && jq -e '.items | type == "array"' "$WORK/volumes.json" >/dev/null 2>&1; }; then
    echo "== longhorn replicas on $NODE (unread) =="
    unread "replicas.longhorn.io or volumes.longhorn.io did not read back as a list"
elif ! jq -c --arg n "$NODE" --slurpfile vols "$WORK/volumes.json" '
        def num: if . == null then null else (tostring | tonumber? // null) end;
        def actual_bytes: (num | numbers | select(. >= 0 and . <= 9223372036854775807 and floor == .)) // null;
        def volume_name: (strings | select(length <= 253
            and test("^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*\\z"))) // null;
        [.items[] | select(.spec.nodeID == $n)
         | (.spec.volumeName | volume_name) as $v
         | (if $v == null then null else [$vols[0].items[] | select(.metadata.name == $v)][0] end) as $vo
         | ($vo.status.kubernetesStatus // {}) as $ks
         | { name: .metadata.name, vol: $v, found: ($vo != null),
             claim: (if ($ks.pvcName // "") != "" then "pvc \($ks.namespace)/\($ks.pvcName)" else "no claim" end),
             size: ($vo.spec.size | num), actual: ($vo.status.actualSize | actual_bytes),
             disk: (.spec.diskID // "none"),
             health: (if (.spec.failedAt // "") != "" then "failed"
                      elif (.spec.healthyAt // "") != "" then "healthy"
                      else "not yet healthy (rebuilding, or never finished)" end) }]
        | sort_by(if .actual == null then [1, .name] else [0, -.actual, .name] end)' \
        "$WORK/replicas.json" > "$WORK/replica-rows.json" 2> "$WORK/replica-rows.err"; then
    echo "== longhorn replicas on $NODE (unread) =="
    unread "Longhorn replica estimates could not be read: $(tr '\n' ' ' < "$WORK/replica-rows.err")"
else
    # The orphan join (backlog 7aeae95b): every volume's name, and each
    # replica ON THIS NODE with the data directory it names — data on this
    # node's disk is used only by a replica on this node. A replica naming
    # none is kept as "" so the join can say it is blind there. A volume
    # list empty while replicas exist is no evidence that a volume is gone.
    # A join that stops is an unread section like any other (backlog
    # fda4cf37): the rows below still print, then CANNOT ANSWER, exit 1.
    join_unread=""
    jq -c --arg n "$NODE" --slurpfile vols "$WORK/volumes.json" '
        ([$vols[0].items[] | .metadata.name | strings]) as $names
        | if ($names | length) == 0 and (.items | length) > 0 then
              {unjoined: "volumes.longhorn.io listed no volume while replicas.longhorn.io lists \(.items | length) replica(s)"}
          else
              ([.items[] | select((.spec.healthyAt // "") != "" and (.spec.failedAt // "") == ""
                                  and (.metadata.deletionTimestamp // "") == ""
                                  and (.spec.nodeID // "") != "")
                | {vol: .spec.volumeName, node: .spec.nodeID, dir: ((.spec.dataDirectoryName | strings) // "")}]) as $healthy
              | {volumes: $names,
               # What each volume is worth without an orphan (the evidence
               # section below): a figure not reported stays null.
               states: [$vols[0].items[] | select(.metadata.name | type == "string")
                        | .metadata.name as $v
                        | {name: $v, state: ((.status.state | strings) // null),
                           robustness: ((.status.robustness | strings) // null),
                           wanted: ((.spec.numberOfReplicas | numbers | select(. >= 1 and floor == .)) // null),
                           healthy: [$healthy[] | select(.vol == $v) | {node, dir}]}],
               replicas: [.items[] | select(.spec.nodeID == $n)
                          | {name: (.metadata.name // "unnamed"),
                             dir: ((.spec.dataDirectoryName | strings) // "")}]}
          end' "$WORK/replicas.json" > "$WORK/owners.json" 2> "$WORK/owners.err" \
        || {
            join_unread="replicas.longhorn.io and volumes.longhorn.io could not be read for a join"
            jq -cn --arg why "$join_unread" '{unjoined: $why}' > "$WORK/owners.json"
        }
    jq -r --arg n "$NODE" "$GIB"'
        "== longhorn replicas on \($n) (\(length)) ==",
          (if length == 0 then "none" else .[]
           | if .vol == null then "replica \(.name): volume name unknown, disk \(.disk), \(.health)"
             elif .found then "replica \(.name): volume \(.vol) (\(.claim)), size \(.size | gib) GiB, volume actual \(if .actual == null then "unknown" else "\(.actual | gib) GiB" end), disk \(.disk), \(.health)"
             else "replica \(.name): volume \(.vol) is not in volumes.longhorn.io, disk \(.disk), \(.health)" end end)' \
        "$WORK/replica-rows.json"
    # Several replica rows can point to the same volume estimate. Count
    # it once here. Without a volume name we cannot tell which estimates
    # overlap. Measuring node allocation needs separate evidence.
    rep_line="$(jq -r "$GIB"'
        map(select(.vol != null)) as $named
        | (length - ($named | length)) as $unresolved
        | ($named | unique_by(.vol)) as $volumes
        | [$volumes[] | .actual | numbers] as $known
        | ($volumes | length) as $total
        | ($known | length) as $reported
        | "\(length) longhorn replica(s), \(
            if $unresolved > 0 then "volume actual-size estimates: unknown (\($unresolved) replica(s) have no usable volume name)"
            elif $total == 0 then "no volume actual-size estimates"
            elif $reported == 0 then "volume actual-size estimates: unknown (0 of \($total) distinct volume(s) reported a size)"
            elif $reported < $total then
                "volume actual-size estimates: incomplete (\($known | add | gib) GiB from \($reported) of \($total) distinct volume(s), \($total - $reported) unknown)"
            else "volume actual-size estimates for \($total) distinct volume(s): \($known | add | gib) GiB"
            end)"' "$WORK/replica-rows.json")"
    if ! jq_doc_file "$WORK/replica-rows.json"; then
        unread "Longhorn replica estimates did not read back as one JSON document"
    else
        cp "$WORK/replica-rows.json" "$WORK/replicas-read.json"
        if jq -e 'any(.[]; .actual == null)' "$WORK/replica-rows.json" >/dev/null; then
            unread "Longhorn volume actual-size estimates are incomplete"
        fi
    fi
    [ -z "$join_unread" ] || unread "$join_unread: $(tr '\n' ' ' < "$WORK/owners.err")"
fi

echo
echo "== longhorn disks on $NODE =="
# The orphans below are joined to these disks by UUID; until the Longhorn
# node reads back, every join says why it could not be made.
echo '{"unjoined":"nodes.longhorn.io was not read"}' > "$WORK/lhdisks.json"
# shellcheck disable=SC2086
if $K get nodes.longhorn.io "$NODE" -n "$LH" -o json --request-timeout=20s > "$WORK/lhnode.json" 2> "$WORK/lhnode.err"; then
    if jq_doc_file "$WORK/lhnode.json" && jq -e --arg n "$NODE" '.metadata.name == $n' "$WORK/lhnode.json" >/dev/null 2>&1; then
        # The listing and the join read the same fields, so one bad value
        # can stop both: it is said once (backlog fda4cf37).
        disks_unread=""
        jq -r "$GIB"'
            . as $N | [(.spec.disks // {}) | to_entries[] | .key as $d | .value as $ds
             | ($N.status.diskStatus // {})[$d] as $st
             | "longhorn disk \($d) (\($ds.path // "no path")): maximum \($st.storageMaximum | gib) GiB, reserved \($ds.storageReserved | gib) GiB, scheduled \($st.storageScheduled | gib) GiB, available \($st.storageAvailable | gib) GiB"]
            | if . == [] then "longhorn node: declares no disk" else sort[] end' "$WORK/lhnode.json" 2> "$WORK/lhdisks.err" \
            || disks_unread="the disks of nodes.longhorn.io could not be listed"
        jq -c '. as $N | [(.spec.disks // {}) | keys[] | {name: ., uuid: (($N.status.diskStatus // {})[.].diskUUID // ""),
                maximum: ($N.status.diskStatus // {})[.].storageMaximum}]
            | {map: ([.[] | select(.uuid != "") | {key: .uuid, value: .name}] | from_entries),
               maximum: ([.[] | select(.uuid != "") | {key: .uuid, value: .maximum}] | from_entries),
               unreported: ([.[] | select(.uuid == "")] | length)}' "$WORK/lhnode.json" > "$WORK/lhdisks.json" 2>> "$WORK/lhdisks.err" \
            || {
                disks_unread="the disks of nodes.longhorn.io could not be read for a join"
                jq -cn --arg why "$disks_unread" '{unjoined: $why}' > "$WORK/lhdisks.json"
            }
        [ -z "$disks_unread" ] || unread "$disks_unread: $(tr '\n' ' ' < "$WORK/lhdisks.err")"
    else
        unread "nodes.longhorn.io $NODE did not read back as that node"
    fi
elif grep -q NotFound "$WORK/lhnode.err"; then
    echo "longhorn node: NOT FOUND — nodes.longhorn.io holds no $NODE, so Longhorn keeps no disk there"
    jq -cn --arg n "$NODE" '{unjoined: "nodes.longhorn.io holds no \($n)"}' > "$WORK/lhdisks.json"
else
    unread "nodes.longhorn.io $NODE: $(tr '\n' ' ' < "$WORK/lhnode.err")"
fi

# --- Longhorn orphans -----------------------------------------------------------
# WHY (backlog 7aeae95b, 2026-11-10; still so on 2026-11-23, ops dbdb0271):
# cp-1's nodefs held about 106 GiB that no section above names, and the
# candidate holder — replica data no live replica owns — is what Longhorn
# records as orphans.longhorn.io, which this read never asked for. Design
# 3627da44 decides the shape: each orphan on the node by name, type, its
# disk joined to the disks the Longhorn node declares, and its identity.
# An Orphan carries no size, so this names what holds data and never says
# how much: a count is not bytes. The Talos API would not size one either:
# its DiskUsage adds up each file's length (Talos v1.13.8 source, read
# 2026-12-13), and a Longhorn replica's files are sparse, so a length is
# not what they hold of the disk. The list is the server's own body (get
# --raw), because an ordinary get reassembles a generic List and drops the
# resourceVersion and continue token that tell a complete list from a page
# (the review of car 22530460) — and a page is unread, never empty. The
# disk name and path an orphan reports are printed on its row as data and
# never followed (review f6c42e2f, 2026-12-04): the path is what ties an
# orphan's bytes to nodefs (/var/lib/longhorn) rather than to a separate
# Longhorn disk, and an orphan whose UUID the node no longer declares has
# no other location. Those values are free text, some made on the host, so
# one carrying a control character — which could print as a forged row or
# a "none" — makes the section unread. Control means C0, DEL and C1 (NEL,
# U+0085, among them), the line and paragraph separators U+2028/2029, and
# the bidi formatting marks, overrides and isolates, which reorder what a
# reader sees (review 499b43cc, N3; below 32 alone let them through); the
# refusal echoes the value with each one as "?". The list's resourceVersion is
# checked, then written to stderr only: it is the cluster's revision and
# moves with every write anywhere, so on stdout two reads of one node's
# state would differ — and the verb declares separate-streams capture, or
# the runner records the two together (N2). For the same reason the
# heading counts this node's orphans only, never the namespace's (N1).
# Fifty rows are named; the counts, on the node and by disk, are always
# complete.
echo
orph_line="longhorn orphans unread"
orph_count=null
ORPHANS="/apis/longhorn.io/v1beta2/namespaces/$LH/orphans"
ORPHAN_ROWS=50
# shellcheck disable=SC2086
if ! $K get --raw "$ORPHANS" --request-timeout=20s > "$WORK/orphans.json" 2> "$WORK/orphans.err"; then
    echo "== longhorn orphans on $NODE (unread) =="
    unread "orphans.longhorn.io: $(tr '\n' ' ' < "$WORK/orphans.err")"
elif ! jq_doc_file "$WORK/orphans.json" \
        || ! jq -e '.apiVersion == "longhorn.io/v1beta2" and .kind == "OrphanList"
            and (.metadata.resourceVersion | type == "string" and length > 0)
            and ((.metadata.continue // "") == "") and ((.metadata.remainingItemCount // 0) == 0)
            and (.items | type == "array") and all(.items[]; type == "object")' "$WORK/orphans.json" >/dev/null 2>&1; then
    echo "== longhorn orphans on $NODE (unread) =="
    unread "orphans.longhorn.io did not read back as one complete OrphanList (a continue token, remaining items or no resourceVersion is a page, never an empty list)"
# A render that fails is unread too: a section that prints nothing must
# never read as a node with no orphans.
elif ! jq -r --arg n "$NODE" --argjson max "$ORPHAN_ROWS" --slurpfile d "$WORK/lhdisks.json" \
        --slurpfile o "$WORK/owners.json" "$UNSAFE"'
        $d[0] as $D
        | $o[0] as $O
        | def disk: (.spec.parameters.DiskUUID // "") as $u
            | if $u == "" then "disk unreported"
              elif $D.unjoined then "disk \($u) (unjoined: \($D.unjoined))"
              elif $D.map[$u] then "disk \($D.map[$u]) (\($u))"
              elif $D.unreported > 0 then "disk \($u) (unjoined: a disk nodes.longhorn.io declares on \($n) reports no UUID)"
              else "disk \($u) (not a disk nodes.longhorn.io declares on \($n))" end;
          def data: .spec.parameters as $p
            | if ($p.DataName // "") != "" then "data \($p.DataName)"
              elif ($p.InstanceName // "") != "" then "instance \($p.InstanceName)"
              else "data unreported" end;
          def told: if (. // "") == "" then "unreported" else . end;
          def where: .spec.parameters as $p
            | if ($p.DiskName // "") == "" and ($p.DiskPath // "") == "" then "reported location none"
              else "reported disk name \($p.DiskName | told) path \($p.DiskPath | told)" end;
          def control: type == "string" and (explode | any(unsafe));
          # Who owns the data (backlog 7aeae95b, design 3627da44): a replica
          # on this node naming the orphan data directory as a whole string,
          # and the volumes whose name the data name begins with. The second
          # is a fact about two strings and no more: Longhorn v1.11.3 has no
          # helper mapping a data directory to a volume (its source, read
          # 2026-12-11). Unknown is said, never answered as none.
          def owner: (.spec.parameters // {}) as $p
            | ($p.DataName // "") as $dn
            | if ($dn | type) != "string" or $dn == "" then
                  (if ($p.InstanceName // "") != "" then {k: "not replica data", t: "not replica data"}
                   else {k: "no data name", t: "ownership unknown: no data name"} end)
              elif $O.unjoined then {k: "unjoined", t: "ownership unjoined: \($O.unjoined)"}
              else
                  ([$O.replicas[] | select(.dir == $dn) | .name]) as $users
                  | ([$O.replicas[] | select(.dir == "")] | length) as $blind
                  | ([$O.volumes[] | select(. as $v | $dn | startswith("\($v)-"))] | sort) as $vols
                  | (if $vols == [] then "its name begins with no volume volumes.longhorn.io lists"
                     else "its name begins with volume \($vols | join(" ")), which volumes.longhorn.io lists" end) as $vt
                  | if $users != [] then
                        {k: "named by a replica", t: "IN USE: a replica on \($n) names this data directory (\($users | join(" "))); \($vt)"}
                    elif $blind > 0 then
                        {k: "in use unknown", t: "in use unknown: \($blind) replica(s) on \($n) report no data directory; \($vt)"}
                    elif $vols != [] then
                        {k: "no replica, name of a listed volume", t: "no replica on \($n) names this data directory; \($vt)"}
                    else
                        {k: "no replica, name of no listed volume", t: "no replica on \($n) names this data directory; \($vt)"}
                    end
              end;
          def owner_order: ["unjoined", "named by a replica", "in use unknown", "no replica, name of a listed volume",
              "no replica, name of no listed volume", "no data name", "not replica data"];
        ([.items[] | select(.spec.nodeID == $n)] | sort_by(.metadata.name)) as $mine
        | ([$mine[] | .metadata.name, .metadata.uid, .metadata.deletionTimestamp, .spec.orphanType,
            (.spec.parameters | objects | .DiskUUID, .DiskName, .DiskPath, .DataName, .InstanceName)]
           + [($O.replicas // [])[] | .name]
           | map(select(control))) as $bad
        | ([$mine[] | owner | .k]) as $kinds
        | if $bad != [] then error("a value an orphan reports carries a control character: \($bad[0] | explode | map(if unsafe then 63 else . end) | implode | @json)") else . end
        | "== longhorn orphans on \($n) (\($mine | length)) ==",
          if $mine == [] then "none" else
            ($mine[:$max][]
             | "orphan \(.metadata.name): \(.spec.orphanType // "type unreported"), \(disk), \(where), \(data), uid \(.metadata.uid // "unreported")\(if (.metadata.deletionTimestamp // "") != "" then ", DELETING since \(.metadata.deletionTimestamp)" else "" end); \(owner.t)"),
            (if ($mine | length) > $max then "... \(($mine | length) - $max) more orphan(s) on \($n), not listed; the count above and by disk is complete" else empty end),
            "by disk: \([$mine[] | disk] | group_by(.) | map("\(.[0]) \(length)") | join("; "))",
            "by ownership: \([owner_order[] as $k | ([$kinds[] | select(. == $k)] | length) as $c
                              | select($c > 0) | "\($k) \($c)"] | join("; "))",
            "an Orphan object carries no size: this names what holds data, not how much"
          end' "$WORK/orphans.json" > "$WORK/orphans.out" 2> "$WORK/orphans.jq"; then
    echo "== longhorn orphans on $NODE (unread) =="
    unread "orphans.longhorn.io could not be rendered: $(tr '\n' ' ' < "$WORK/orphans.jq")"
else
    cat "$WORK/orphans.out"
    echo "node-disk-usage: orphans.longhorn.io read as one complete list at resourceVersion $(jq -r .metadata.resourceVersion "$WORK/orphans.json")" >&2
    orph_line="$(jq -r --arg n "$NODE" '[.items[] | select(.spec.nodeID == $n)] | "\(length) longhorn orphan(s), unsized"' "$WORK/orphans.json")"
    orph_count="${orph_line%% *}"
fi

# --- what an orphan's removal would rest on -----------------------------------
# WHY (backlog 7aeae95b, run 7be90bbf, 2026-12-13). Design 3627da44 asks,
# before any reclaim is proposed, for each candidate's reported owner and
# conditions and for its replica checks, and David's answer to its Q1
# refuses a control plane until ownership evidence is recorded. The rows
# above name seven replica orphans on cp-1 (ops 67e754c3) and say neither.
# The conditions are not a detail. In Longhorn v1.11.3
# (orphan_controller.go, read 2026-12-13) deleting a replica orphan whose
# DataCleanable is not True, or whose owner is not its node, removes the
# object and leaves the data on the disk.
#
# A volume is "whole without it" only when Longhorn calls it healthy AND
# it has its wanted number of healthy replicas that are known to be some
# other directory: a replica on this node naming this directory, or naming
# none, does not count. A replica healthy by its record is healthyAt set,
# failedAt empty, not being deleted. A state or a count Longhorn does not
# report is unknown, never whole. Engines are not read. Messages are the
# controller's own words, each unsafe character as "?"; one over 200
# characters is cut and ends "... [cut]", the 200 counting that mark.
if [ "$orph_count" != null ] && [ "$orph_count" -gt 0 ]; then
    echo
    if ! jq -r --arg n "$NODE" --argjson max "$ORPHAN_ROWS" --slurpfile o "$WORK/owners.json" "$UNSAFE"'
            $o[0] as $O
            | def clean: tostring | explode | map(if unsafe then 63 else . end) | implode
                | if length > 200 then .[:191] + "... [cut]" else . end;
              def told: if (. // "") == "" then "unreported" else clean end;
              def condition($t): [.status.conditions | arrays | .[] | objects | select(.type == $t)][0];
              def status($t): "\($t) \(condition($t) | .status | told)";
              def said($t): condition($t) as $c
                | status($t)
                  + (if ($c.reason // "") != "" then " (\($c.reason | clean))" else "" end)
                  + (if ($c.message // "") != "" then ", message \($c.message | clean | @json)" else "" end);
              def named: (.spec.parameters.DataName // "") != "";
              def replica_data: .spec.orphanType == "replica" or named;
              # The volumes the data name begins with, each judged without
              # this directory; the same two-string fact as the row above.
              def judged: .spec.parameters.DataName as $dn
                | [$O.states[] | select(.name as $v | $dn | startswith("\($v)-"))
                   | ([.healthy[] | select(.node != $n or (.dir != "" and .dir != $dn)) | .node | clean] | sort) as $h
                   | { k: (if .wanted == null or (.robustness // "unknown") == "unknown" or .robustness == "" then "unknown"
                           elif .robustness == "healthy" and ($h | length) >= .wanted then "whole without it"
                           else "not whole without it" end),
                       t: "volume \(.name): \(if (.state // "") == "" then "state unreported" else .state | clean end), \(
                           if (.robustness // "") == "" then "robustness unreported"
                           elif .robustness == "unknown" then "robustness unknown"
                           else .robustness | clean end), \($h | length)\(if .wanted == null then "" else " of \(.wanted) wanted" end) replica(s) healthy apart from this directory\(
                           if $h == [] then "" else " (\($h | join(", ")))" end)\(if .wanted == null then ", wanted count unreported" else "" end)" }];
              def volume:
                if named | not then {k: "unknown", t: "volume unknown: no data name"}
                elif $O.unjoined then {k: "unjoined", t: "volume unjoined: \($O.unjoined)"}
                else judged as $j
                  | if $j == [] then {k: "no listed volume", t: "its name begins with no listed volume"}
                    # A name that begins with two volumes is judged by the worse.
                    else {k: [("not whole without it", "unknown", "whole without it") | select(. as $k | any($j[]; .k == $k))][0],
                          t: ([$j[].t] | join("; "))} end
                end;
            ([.items[] | select(.spec.nodeID == $n)] | sort_by(.metadata.name)) as $mine
            | [$mine[] | select(replica_data)] as $data
            | "== longhorn orphan evidence on \($n): what a removal would rest on ==",
              ($mine[:$max][]
               | "orphan \(.metadata.name): owner \(.status.ownerID | told), \(
                   if replica_data then "\(said("DataCleanable")), \(said("Error")); \(volume.t)"
                   else "\(said("InstanceExist")), \(said("Error")); not replica data" end)"),
              (if ($mine | length) > $max then "... \(($mine | length) - $max) more orphan(s) on \($n), not listed; the counts below are complete" else empty end),
              (if $data == [] then empty else
                "by controller, replica data: \([$data[] | status("DataCleanable")] | group_by(.) | sort_by(-length, .[0]) | map("\(.[0]) \(length)") | join("; "))",
                ([$data[] | volume.k] as $k
                 | "by volume, replica data: \([("unjoined", "whole without it", "not whole without it", "unknown", "no listed volume") as $w
                     | ([$k[] | select(. == $w)] | length) as $c | select($c > 0) | "\($w) \($c)"] | join("; "))") end),
              "Longhorn\u0027s records as read, a replica healthy by its healthyAt, failedAt and deletion time: what a removal would rest on, never permission for one"' \
            "$WORK/orphans.json" > "$WORK/evidence.out" 2> "$WORK/evidence.jq"; then
        echo "== longhorn orphan evidence on $NODE (unread) =="
        unread "what an orphan's removal would rest on could not be rendered: $(tr '\n' ' ' < "$WORK/evidence.jq")"
    else
        cat "$WORK/evidence.out"
    fi
fi

# --- the nodefs arithmetic --------------------------------------------------------
# WHY (backlog 7aeae95b). Every reader of this verb subtracted the sections
# above from nodefs used by hand — cp-1's "about 106 GiB" since 2026-11-10 —
# and one took the Node's compressed image sizes for imagefs. Design
# 3627da44 lets the read print that subtraction as one clearly labelled
# approximate comparison with its formula, its limits and its unknowns; the
# exact remainder stays unavailable, on the line after it. The rules here:
#   * a figure is subtracted only where it is ON nodefs. No API names a
#     filesystem's identity, so capacity stands for it: the kubelet and
#     Longhorn both state statfs blocks times block size, so one filesystem
#     reads the same to the byte in both. Equal is nodefs, more than 1%
#     apart is another filesystem, and between the two is not established;
#   * nothing is subtracted twice. imagefs holds every running container's
#     writable layer, so a pod counts for its ephemeral bytes without them,
#     and containerfs is containerd's same answer under a second name. Each
#     replica is counted, not each volume: each keeps its own copy;
#   * an unknown figure leaves what is left unknown, never zero. The known
#     figures still bound it from above, and that is printed as a bound;
#   * figures that exceed nodefs used contradict each other: said, never
#     clamped to zero.
# An unknown figure here does not change the exit: a section that could not
# be read has already said CANNOT ANSWER. The kubelet's own times for the
# two figures go to stderr, as the orphan list's resourceVersion does: they
# move with every read.
echo
if ! jq -rn --arg n "$NODE" --argjson orphans "$orph_count" --slurpfile s "$WORK/summary-read.json" \
        --slurpfile r "$WORK/replicas-read.json" --slurpfile d "$WORK/lhdisks.json" "$GIB$POD_BYTES"'
        $s[0] as $S | $r[0] as $R | $d[0] as $D
        | ($S.node.fs.usedBytes | byte_count) as $used
        | ($S.node.fs.capacityBytes | byte_count) as $nodefs
        | def place($capacity): ($capacity | byte_count) as $c
            | if $c == null or $nodefs == null then "unknown"
              elif $c == $nodefs then "nodefs"
              elif ($c - $nodefs | if . < 0 then -. else . end) * 100 > $nodefs then "elsewhere"
              else "unknown" end;
          # One figure: its bytes on nodefs (null when unknown) and why.
          def known($bytes; $why): {bytes: $bytes, says: "\($bytes | gib) GiB (\($why))"};
          def unknown($why): {bytes: null, says: "unknown (\($why))"};
          def images: $S.node.runtime.imageFs as $i | $S.node.runtime.containerFs as $c
            | ($i.usedBytes | byte_count) as $b
            | if $b == null then unknown("the summary reports no imagefs used bytes")
              elif $c != null and ([$c.usedBytes, $c.capacityBytes] != [$i.usedBytes, $i.capacityBytes]) then
                  unknown("containerfs reports other figures than imagefs, and which bytes are on nodefs is not established")
              else place($i.capacityBytes)
                | if . == "nodefs" then known($b; "its capacity is nodefs\u0027s to the byte, so it is read as the same filesystem\(
                      if $c == null then "" else "; containerfs reports the same figures and is not subtracted again" end)")
                  elif . == "elsewhere" then known(0; "it is another filesystem, of \($i.capacityBytes | gib) GiB")
                  else unknown("whether it is on nodefs is not established: its capacity is unreported, or close to nodefs\u0027s and not equal") end
              end;
          def pods: [$S.pods[] | pod_ephemeral as $eph
              | ((try .containers catch "unreadable") | if . == null then [] else . end) as $cs
              | ($cs | sum_bytes(.rootfs.usedBytes)) as $layers
              | ($cs | sum_bytes(.logs.usedBytes)) as $logs
              | if $eph == null or $layers == null or $logs == null or $layers > $eph then null else $eph - $layers end] as $p
            | ([$p[] | select(. == null)] | length) as $bad
            | if $bad > 0 then
                  unknown("\($bad) of \($p | length) pod(s) report ephemeral, container layer or log bytes this read cannot use")
              else known($p | add // 0; "\($p | length) pod(s), each pod\u0027s ephemeral bytes without its container layers, which imagefs already holds") end;
          def replicas: if $R == null then unknown("the replicas and their volumes were not read")
              else [$R[] | . + {place: (.disk as $u | place(($D.maximum // {})[$u]))}] as $rows
                | [$rows[] | select(.place == "nodefs")] as $here
                | ([$rows[] | select(.place == "unknown")] | length) as $lost
                | ([$rows[] | select(.place == "elsewhere")] | length) as $away
                | ([$here[] | select(.health != "healthy" or .actual == null)] | length) as $bad
                | if $lost > 0 then unknown("\($lost) of \($rows | length) replica(s) are on a disk this read cannot place on or off nodefs")
                  elif $bad > 0 then unknown("\($bad) of \($rows | length) replica(s) are on nodefs without being healthy or without a volume estimate")
                  else known([$here[] | .actual] | add // 0; "\($here | length) healthy replica(s) on a disk whose capacity is nodefs\u0027s to the byte, each at its volume\u0027s actual-size estimate\(
                      if $away > 0 then "; \($away) on another filesystem, not subtracted" else "" end)") end
              end;
        "== nodefs arithmetic on \($n) (approximate; nodefs used less what the sections above place on it) ==",
        if $used == null then "unavailable: the summary that holds nodefs used was not read, or reports none"
        else
            images as $images | pods as $pods | replicas as $replicas
            | [$images.bytes, $pods.bytes, $replicas.bytes] as $figures
            | ($used - ([$figures[] | numbers] | add // 0)) as $left
            | "nodefs used: \($used | gib) GiB",
              "less imagefs used: \($images.says)",
              "less pod logs and local storage: \($pods.says)",
              "less longhorn replicas: \($replicas.says)",
              (if $left < 0 then
                   "left unexplained: cannot be stated — the known figures above exceed nodefs used by \(-$left | gib) GiB, so they do not describe one set of bytes"
               elif any($figures[]; . == null) then
                   "left unexplained: unknown, because a figure above is unknown; at most \($left | gib) GiB, which is nodefs used less the known figures only"
               else "left unexplained: \($left | gib) GiB, approximately" end),
              (if $left < 0 then empty
               elif $orphans == null then
                   "the longhorn orphans were not read: what any hold on nodefs is inside that figure, unnamed"
               elif $orphans == 0 then "no longhorn orphan is recorded on \($n)"
               else "the \($orphans) longhorn orphan(s) named above are unsized: what they hold on nodefs is inside that figure, so what is neither named nor an orphan\u0027s is at most that" end),
              (if $left < 0 then empty else
                   "no read here measures etcd, host logs, containerd\u0027s compressed image content or data directories Longhorn does not record: what they hold is inside that figure too" end),
              "this is arithmetic between figures read at different times, not a measurement, not ownership and not bytes to reclaim; a volume\u0027s actual size is Longhorn\u0027s estimate, not what its replica allocates here"
        end' > "$WORK/arithmetic.out" 2> "$WORK/arithmetic.jq"; then
    echo "== nodefs arithmetic on $NODE (unread) =="
    unread "the nodefs arithmetic could not be rendered: $(tr '\n' ' ' < "$WORK/arithmetic.jq")"
else
    cat "$WORK/arithmetic.out"
    jq -r 'def told: if type == "string" and test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]{8,18}(Z|[+-][0-9]{2}:[0-9]{2})\\z") then . else "a time it does not report" end;
        if . == null then empty else
            "node-disk-usage: nodefs used is as of \(.node.fs.time | told) and imagefs used as of \(.node.runtime.imageFs.time | told); Longhorn\u0027s volume estimates and disk capacities report no time"
        end' "$WORK/summary-read.json" >&2
fi

echo
echo "nodefs remainder: unavailable as an exact figure (the filesystem and object figures do not establish disjoint allocated bytes on nodefs)"
echo "node-disk-usage: $NODE — $fs_line; $eph_line; $rep_line; $orph_line"
[ -z "$UNREAD" ] || node_fail "some of $NODE's disk could not be read, and an unread section is not an empty one: $UNREAD"
