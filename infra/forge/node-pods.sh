#!/usr/bin/env bash
# node-pods.sh — READ-ONLY: every pod the cluster has placed on one node,
# with its namespace, name, phase, images and owner. The ops verb
# `node-pods`.
#
#   node-pods.sh <node>
#
# WHY IT EXISTS (backlog 01927489). join-a-node's `prove` step asks for
# the `workload` a new node ran and the `evidence` that it ran it. w-2's
# join (829f75a8) answered with the DaemonSet pods the cluster had placed
# there, read by hand; no verb listed the pods on a node (node-status
# reads them only to judge a drain, and prints none), so w-3's join
# (aca68557) had no door to that answer.
#
# WHAT IT PRINTS: one inventory line per pod in every phase, sorted by
# namespace/name. A Succeeded probe is evidence too.
#
#   pod <namespace>/<name> <phase> image <image>[,<image>…] [init <image>[,…]] owner <kind name>
#
# then each counted pod's request and, beside it, what the kubelet says
# it uses (both blocks are described below), a typed allocation record
# with a forge wall-clock window, and a closing count by phase. The list
# uses the API server's filter (`fieldSelector=spec.nodeName=<node>`).
#
# A WRONG TARGET ANSWERS INSTEAD OF ERRORING (CLAUDE.md §Doors): a field
# selector on a node the cluster does not hold answers an empty list. So
# the Node itself is read first, and a node that is not there fails
# (exit 1) rather than reading as a node with nothing on it; a list that
# could not be read prints CANNOT ANSWER and fails the same way.
#
# THE BOUND is node-status's: one DNS label the estate registry declares
# once, not retired, with a talos-* role — a control plane may be READ.
# Every call is a `kubectl get` through the forge's ops_kubectl door;
# nothing is written. Exit 78 is a refusal, exit 1 an unread answer.
set -uo pipefail

ME=node-pods
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/forge/cluster-node-lib.sh
. "$HERE/cluster-node-lib.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

[ $# -eq 1 ] || node_refuse "usage: node-pods.sh <node> — the node and nothing else"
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
# The Node first: an absent one fails here, never as an empty list below.
allocation_clock=read
allocation_from="$(date -u +%Y-%m-%dT%H:%M:%SZ)" || allocation_clock=unknown
node_get "$NODE"

echo "node-pods: $NODE — READ-ONLY; nothing is written"
# Read the native list: ordinary kubectl get assembles a generic List
# without the API server's revision or continuation witness (2b7c78f8).
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K get --raw "/api/v1/pods?fieldSelector=spec.nodeName%3D$NODE" --request-timeout=30s \
        > "$WORK/pods.json" 2> "$WORK/pods.err"; then
    echo "CANNOT ANSWER — kubectl get pods on $NODE: $(tr '\n' ' ' < "$WORK/pods.err")"
    node_fail "the pods on $NODE could not be read, and an unread node is not an empty one"
fi
allocation_to="$(date -u +%Y-%m-%dT%H:%M:%SZ)" || allocation_clock=unknown
if ! pod_resource_version=$(
    {
        jq_doc_file "$WORK/pods.json" && jq -ers '
            if length != 1 then error("expected one PodList") else .[0] end
            | if .apiVersion != "v1" or .kind != "PodList" or (.items | type) != "array"
              then error("expected a native core/v1 PodList") else .metadata end
            | if type != "object" then error("PodList metadata is unreadable") else . end
            | if ((has("continue") and .continue != "")
                  or (has("remainingItemCount") and .remainingItemCount != 0))
              then error("PodList is incomplete or has malformed pagination metadata") else . end
            | .resourceVersion
            | if type == "string" and length > 0 and length <= 253 and test("^[A-Za-z0-9._-]+$")
              then . else error("PodList resourceVersion is unreadable") end
            ' "$WORK/pods.json"
    } 2> "$WORK/pods.jq"
); then
    reason="$(tr '\n' ' ' < "$WORK/pods.jq")"
    jq -nr --arg node "$NODE" --arg reason "${reason:-PodList could not be read}" \
        '"pod-allocation-v1 " + ({status: "unknown", node: $node, reason: $reason} | tojson)'
    node_fail "the pods on $NODE could not be qualified: ${reason:-PodList could not be read}"
fi
if ! jq -r '[.items[]
        | ([.metadata.ownerReferences[]? | select(.controller != false)] | .[0] // null) as $o
        | { ref: "\(.metadata.namespace)/\(.metadata.name)",
            phase: (.status.phase // "Unknown"),
            images: ([.spec.containers[]?.image] | join(",")),
            init: ([.spec.initContainers[]?.image] | join(",")),
            owner: (if (.metadata.annotations // {})["kubernetes.io/config.mirror"] != null then "static mirror pod"
                    elif $o == null then "no owner"
                    else "\($o.kind) \($o.name)" end) }]
        | sort_by(.ref)[]
        | "pod \(.ref) \(.phase) image \(if .images == "" then "none" else .images end)\(if .init != "" then " init " + .init else "" end) owner \(.owner)"' \
        "$WORK/pods.json" > "$WORK/lines" 2> "$WORK/pods.jq"; then
    echo "CANNOT ANSWER — the pod list for $NODE would not parse: $(tr '\n' ' ' < "$WORK/pods.jq")"
    node_fail "the pods on $NODE could not be read, and an unread node is not an empty one"
fi
summary="$(jq -r '[.items[] | .status.phase // "Unknown"] | group_by(.) | map("\(length) \(.[0])") | join(", ")' "$WORK/pods.json")"
n="$(grep -c '^pod ' "$WORK/lines")"

echo "== pods on $NODE ($n) =="
if [ "$n" -eq 0 ]; then echo "none"; else cat "$WORK/lines"; fi
echo

# WHAT HOLDS THE NODE (backlog 2b7c78f8). On 2026-11-21 builders and a
# gate were refused `Insufficient cpu` on w-1 while the capacity record
# said it had room, and nothing the dev pod could reach said what held
# the box: this verb listed pods without their requests, and `kubectl
# describe node`'s "Allocated resources" block is a read of the Node the
# dev pod is forbidden. So the verb prints that block itself, from the
# two reads it already made:
#
#   requests <namespace>/<name> <phase> cpu <cores> memory <GiB>Gi
#   allocated cpu <sum> of <allocatable> allocatable (<pct>%) on <n> pod(s)
#   allocated memory <sum>Gi of <allocatable>Gi allocatable (<pct>%)
#
# one `requests` line per pod the scheduler still counts (every phase but
# Succeeded and Failed, as describe node counts them), largest CPU first.
# A pod's request is the SCHEDULER's, not a sum of its containers: a
# native sidecar (an init container with restartPolicy Always) runs
# beside everything after it, so it adds; an ordinary init container
# runs alone, so it is a max against what runs with it; the pod's
# overhead adds on top (KEP-753). A gate pod is the case that matters:
# its postgres sidecar's 250m and 3Gi beside the gate's 4 and 8Gi make
# 4.25 and 11Gi, which the record charged as 4 until this car.
#
# NO EVIDENCE IS NOT A PASS: a Node that reports no allocatable, or a
# quantity this reader cannot parse, is CANNOT ANSWER and exit 1 — never
# a sum that counted the unread as nothing.
# shellcheck disable=SC2016 # jq's $vars, not the shell's
DEFS_JQ='
def qty:
  if . == null then 0
  else (tostring) as $t
  | ($t | capture("^(?<n>[0-9]+(\\.[0-9]+)?([eE][-+]?[0-9]+)?)(?<s>Ki|Mi|Gi|Ti|Pi|Ei|m|k|M|G|T|P|E)?$") // null) as $c
  | if $c == null then error("the quantity \($t) is not one this reader parses")
    else ($c.n | tonumber) * ({"": 1, "m": 0.001, "k": 1e3, "M": 1e6, "G": 1e9, "T": 1e12, "P": 1e15, "E": 1e18,
          "Ki": 1024, "Mi": 1048576, "Gi": 1073741824, "Ti": 1099511627776,
          "Pi": 1125899906842624, "Ei": 1152921504606846976}[$c.s // ""])
    end
  end;
def req($r): (.resources.requests // {})[$r] | qty;
def effective($r):
  (reduce (.spec.initContainers // [])[] as $c ({side: 0, init: 0};
      ($c | req($r)) as $q
      | if $c.restartPolicy == "Always" then .side += $q
        else .init = ([.init, $q + .side] | max) end)) as $i
  | ([(.spec.containers // [])[] | req($r)] | add // 0) as $main
  | ([$i.init, $main + $i.side] | max) + ((.spec.overhead // {})[$r] | qty);
def r2: (. * 100 | round) / 100;
def gib: . / 1073741824 | r2;
def counted: [.items[]
   | select((.status.phase // "Unknown") as $p | $p != "Succeeded" and $p != "Failed")
   | {ref: "\(.metadata.namespace)/\(.metadata.name)", phase: (.status.phase // "Unknown"),
      cpu: effective("cpu"), mem: effective("memory")}]
  | sort_by([-.cpu, .ref]);
'
# shellcheck disable=SC2016 # jq's $vars, not the shell's
REQ_JQ="$DEFS_JQ"'
($node[0].status.allocatable // {}) as $a
| if ($a.cpu == null or $a.memory == null) then error("the Node \($name) reports no allocatable cpu and memory") else . end
| counted as $pods
| ($pods | map(.cpu) | add // 0) as $cpu
| ($pods | map(.mem) | add // 0) as $mem
| ($a.cpu | qty) as $acpu | ($a.memory | qty) as $amem
| ($pods[] | "requests \(.ref) \(.phase) cpu \(.cpu | r2) memory \(.mem | gib)Gi"),
  "allocated cpu \($cpu | r2) of \($acpu | r2) allocatable (\(if $acpu > 0 then ($cpu * 100 / $acpu | floor) else "n/a" end)%) on \($pods | length) pod(s)",
  "allocated memory \($mem | gib)Gi of \($amem | gib)Gi allocatable (\(if $amem > 0 then ($mem * 100 / $amem | floor) else "n/a" end)%)"
'
if ! jq -r --slurpfile node "$WORK/node.json" --arg name "$NODE" "$REQ_JQ" \
        "$WORK/pods.json" > "$WORK/requests" 2> "$WORK/requests.jq"; then
    echo "CANNOT ANSWER — $(sed 's/^jq: error ([^)]*): //' "$WORK/requests.jq" | tr '\n' ' ')"
    node_fail "what holds $NODE could not be read, and an unread request is not a zero one"
fi
echo "== requests on $NODE (the pods the scheduler counts; largest CPU first) =="
cat "$WORK/requests"
echo

# Retain the identities behind the rounded request display for a later
# same-window join (2b7c78f8). The timestamps bound sequential reads
# to UTC seconds. These are the Pod's own controller
# references. An independent Job read must still confirm its identity.
# shellcheck disable=SC2016 # jq's $vars, not the shell's
ALLOCATION_JQ="$DEFS_JQ"'
def need($condition; $reason):
  if $condition then . else error({reason: $reason}) end;
def identity:
  type == "string" and length > 0 and length <= 253 and test("^[A-Za-z0-9._-]+$");
def request($cpu; $memory):
  {cpu_cores: $cpu, memory_bytes: $memory}
  | need($cpu >= 0 and $cpu <= 9007199254740991 and $memory >= 0
         and $memory <= 9007199254740991 and ($memory | floor) == $memory;
         "request quantities are outside the evidence range");
def allocation_pod:
  need(.spec.nodeName == $name; "pod assignment does not match the Node")
  | need((.metadata.name | identity) and (.metadata.namespace | identity)
         and (.metadata.uid | identity); "pod identity is unreadable")
  | (.status.phase // "Unknown") as $phase
  | need($phase == "Running" or $phase == "Pending" or $phase == "Unknown";
         "counted pod phase is unreadable")
  | need(.metadata.ownerReferences == null or
         (.metadata.ownerReferences | type == "array" and all(.[];
           type == "object" and (.controller == null or (.controller | type == "boolean"))));
         "pod owner references are unreadable")
  | [.metadata.ownerReferences[]? | select(.controller == true)] as $owners
  | need(($owners | length) <= 1; "multiple controllers for one pod")
  | ($owners[0] // null) as $owner
  | need($owner == null or (($owner.kind | identity) and ($owner.name | identity)
         and ($owner.uid | identity)); "controller identity is unreadable")
  | {namespace: .metadata.namespace, name: .metadata.name, pod_uid: .metadata.uid,
     phase: $phase,
     controller: ($owner | if . == null then null else {kind, name, uid} end),
     request: request(effective("cpu"); effective("memory"))};
def clock_read:
  $clock == "read" and $from != "" and $to != "" and $from <= $to;
def allocation_evidence:
  need(clock_read; "forge sample clock is unreadable")
  | need(($node | length) == 1 and $node[0].kind == "Node" and $node[0].metadata.name == $name
         and ($node[0].metadata.uid | identity); "Node identity is unreadable")
  | [.items[] | select((.status.phase // "Unknown") as $p | $p != "Succeeded" and $p != "Failed")] as $counted
  | need(($counted | length) <= 128; "allocation evidence exceeds 128 pods")
  | ($counted | map(allocation_pod) | sort_by([.namespace, .name])) as $pods
  | need(($pods | unique_by(.pod_uid) | length) == ($pods | length)
         and ($pods | unique_by([.namespace, .name]) | length) == ($pods | length);
         "duplicate pod UID or namespace/name")
  | $node[0].status.allocatable as $allocatable
  | {status: "read", node_uid: $node[0].metadata.uid, pod_resource_version: $version, pods: $pods,
     allocatable: request(($allocatable.cpu | qty); ($allocatable.memory | qty)),
     allocated: request(($pods | map(.request.cpu_cores) | add // 0);
                        ($pods | map(.request.memory_bytes) | add // 0))};
(try allocation_evidence catch {status: "unknown",
  reason: (if type == "object" then .reason else "allocation witnesses could not be read" end)})
  + {node: $name, clock_source: "forge-host-wall-clock",
     observed_from: (if clock_read then $from else null end),
     observed_to: (if clock_read then $to else null end)}
'
if jq -c --slurpfile node "$WORK/node.json" --arg name "$NODE" \
        --arg version "$pod_resource_version" \
        --arg clock "$allocation_clock" --arg from "$allocation_from" \
        --arg to "$allocation_to" "$ALLOCATION_JQ" \
        "$WORK/pods.json" > "$WORK/allocation.json" 2> "$WORK/allocation.jq" \
        && [ "$(wc -c < "$WORK/allocation.json")" -le 16384 ]; then
    printf 'pod-allocation-v1 %s\n' "$(cat "$WORK/allocation.json")"
else
    jq -nr --arg node "$NODE" \
        '"pod-allocation-v1 " + ({status: "unknown", node: $node,
          reason: "allocation witnesses exceeded the output bound or could not be read"} | tojson)'
fi
echo

# WHAT THE PODS USE, BESIDE WHAT THEY ASK (backlog 3469d336). A dev-build
# worker asks 2.5 vCPU and 5Gi (its worker 2 / 4Gi and its postgres
# 500m / 1Gi, infra/dev/dev-build.py), and w-1 admits four of them by that
# request (engineering.toml v9) — a number no one ever compared with what
# a worker uses, because no door read it: this verb printed requests
# only, and the kubelet's /stats/summary, which the forge's door reads
# for disks (node-disk-usage) and for the stack (read-stack-memory), was
# never read for the pods a request is charged to. So, for every pod the
# scheduler counts, in the order above:
#
#   uses <namespace>/<name> <phase> cpu now <cores> avg <cores> request <cores> memory now <GiB>Gi request <GiB>Gi
#   used cpu now <sum> of <sum> requested, memory now <sum>Gi of <sum>Gi requested, on <k> of <n> pod(s) read
#
# `cpu now` is the kubelet's usageNanoCores (a rate over its last
# housekeeping window); `avg` is the pod cgroup's cumulative
# usageCoreNanoSeconds over its age (cpu.time less startTime), so one
# read carries a whole build's mean; `memory now` is the working set.
# The working set is NOT a peak, and the header says so: memory.peak is
# a cgroup file the summary does not carry, so a peak needs readings
# taken through a build, not one. The sums put the read pods' use beside
# the READ pods' request, so a Pending gate the kubelet has no reading
# for cannot make the box look idle.
#
# NO EVIDENCE IS NOT A ZERO: a pod the summary holds no reading for is a
# `uses … unread` line, never a 0, and is left out of both sums; a kubelet
# that does not answer, or a summary that is not this node's, prints the
# block as `(unread)` with the reason and no sum at all. The requests above
# stand either way — they are the API server's answer, and join-a-node,
# which reads this verb for a node's pods, does not need the kubelet.
# shellcheck disable=SC2016 # jq's $vars, not the shell's
USE_JQ="$DEFS_JQ"'
def secs: if . == null then null else (tostring | sub("\\.[0-9]+Z$"; "Z") | try fromdateiso8601 catch null) end;
# Keep both source clocks for subsequent worker evidence. The display
# rows above this evidence still serve older name-based readers; only
# the separately prefixed records have a matching inventory UID.
def evidence_time:
  strings | select(test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\.[0-9]{1,9})?Z$"))
  | sub("\\.[0-9]+Z$"; "Z") as $second
  | select(try (($second | fromdateiso8601 | todateiso8601) == $second) catch false);
def evidence_count:
  numbers | select(. >= 0 and . <= 9007199254740991 and floor == .);
def pod_key: "\(.namespace)/\(.name)";
def unique_by_key(key):
  group_by(key) | map(select(length == 1) | {key: (.[0] | key), value: .[0]}) | from_entries;
def worker_samples($summary):
  [.items[] | .metadata + {phase: .status.phase, node: .spec.nodeName}] as $inventory
  | [$inventory[] | select(.namespace == "boss-dev" and .phase == "Running"
      and .node == $summary.node.nodeName and .labels["boss.dev/purpose"] == "isolated-build")] as $workers
  | if ($workers | length) > 32 then "pod samples unread — isolated worker census exceeds 32 rows"
    else
      ($inventory | unique_by_key(pod_key)) as $pod_names
      | ([$inventory[] | select(.uid | strings | length > 0)] | unique_by_key(.uid)) as $pod_uids
      | ($summary.pods | unique_by_key(.podRef | pod_key)) as $samples
      | $workers[] as $worker
      | ($worker | pod_key) as $key
      | select($worker.uid | strings | length > 0)
      | select($pod_names[$key] != null and $pod_uids[$worker.uid] != null)
      | $samples[$key] as $sample
      | select($sample.podRef.uid == $worker.uid)
      | ($sample.cpu.time | evidence_time) as $cpu_at
      | ($sample.memory.time | evidence_time) as $memory_at
      | ($sample.cpu.usageNanoCores | evidence_count) as $cpu
      | ($sample.memory.workingSetBytes | evidence_count) as $memory
      | {node: $worker.node, namespace: $worker.namespace, name: $worker.name, uid: $worker.uid,
          cpu: {time: $cpu_at, usageNanoCores: $cpu},
          memory: {time: $memory_at, workingSetBytes: $memory}}
      | "pod-sample-v1 \(tojson)"
    end;
($summary[0]) as $s
| ([$s.pods[]? | {key: "\(.podRef.namespace)/\(.podRef.name)", value: .}] | from_entries) as $by
| [counted[] | $by[.ref] as $p
   | . + {held: ($p != null),
          now: ($p.cpu.usageNanoCores // null | if . == null then null else . / 1e9 end),
          ws: ($p.memory.workingSetBytes // null),
          avg: (($p.cpu.time | secs) as $t | ($p.startTime | secs) as $st | ($p.cpu.usageCoreNanoSeconds // null) as $u
                | if $t == null or $st == null or $u == null or $t <= $st then null else $u / 1e9 / ($t - $st) end)}] as $rows
| [$rows[] | select(.now != null and .ws != null)] as $read
| ($rows[]
   | if .now == null or .ws == null
     then "uses \(.ref) \(.phase) unread — the kubelet holds no \(if .held then "CPU and working-set reading for it" else "reading for this pod" end); its request is cpu \(.cpu | r2) memory \(.mem | gib)Gi"
     else "uses \(.ref) \(.phase) cpu now \(.now | r2) avg \(if .avg == null then "unread" else (.avg | r2) end) request \(.cpu | r2) memory now \(.ws | gib)Gi request \(.mem | gib)Gi" end),
  "used cpu now \([$read[].now] | add // 0 | r2) of \([$read[].cpu] | add // 0 | r2) requested, memory now \([$read[].ws] | add // 0 | gib)Gi of \([$read[].mem] | add // 0 | gib)Gi requested, on \($read | length) of \($rows | length) pod(s) read",
  (try worker_samples($s) catch "pod samples unread — invalid worker sample evidence")
'
SUMMARY="/api/v1/nodes/$NODE/proxy/stats/summary?only_cpu_and_memory=true"
# shellcheck disable=SC2086 # K is one line the door prints to be word-split
if ! $K get --raw "$SUMMARY" --request-timeout=20s > "$WORK/summary.json" 2> "$WORK/summary.err"; then
    echo "== use on $NODE (unread) =="
    echo "use unread — $SUMMARY: $(tr '\n' ' ' < "$WORK/summary.err")"
elif ! jq_doc_file "$WORK/summary.json" \
        || ! jq -e --arg n "$NODE" '.node.nodeName == $n and (.pods | type == "array")' "$WORK/summary.json" >/dev/null 2>&1; then
    echo "== use on $NODE (unread) =="
    echo "use unread — $SUMMARY did not read back as $NODE's summary (its first 200 bytes: '$(head -c 200 "$WORK/summary.json" | tr '\n' ' ')')"
elif ! jq -r --slurpfile summary "$WORK/summary.json" "$USE_JQ" "$WORK/pods.json" > "$WORK/use" 2> "$WORK/use.jq"; then
    echo "== use on $NODE (unread) =="
    echo "use unread — the summary would not parse: $(sed 's/^jq: error ([^)]*): //' "$WORK/use.jq" | tr '\n' ' ')"
else
    at="$(jq -r '.node.cpu.time // "an unread time"' "$WORK/summary.json")"
    echo "== use on $NODE (the kubelet's /stats/summary at $at: CPU now and averaged since the pod started; memory is the working set now, not a peak) =="
    cat "$WORK/use"
fi
echo
echo "node-pods: $NODE — $n pod(s): ${summary:-none}"
