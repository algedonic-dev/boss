#!/usr/bin/env bash
# reboot-node.sh — a Talos reboot of ONE node, worker or control plane,
# through a rendered plan a passkey signs. The ops verbs
# `plan-a-node-reboot` (--plan) and `reboot-node` (the write).
#
#   reboot-node.sh --plan <node>
#   reboot-node.sh <node> <plan-sha256>
#
# WHY IT EXISTS (backlog 1695feb6). Design 1bc4b4ed (2026-09-12) said
# reboot, upgrade, reset and etcd membership never become verbs, so a
# Talos reboot was `talosctl -n <address> reboot` typed by hand with the
# admin talosconfig. David reopened that on 2026-10-18: every infra act
# is a website-approved verb, and a rare, risky control-plane act is
# where a rendered plan and a quorum check help most. This is the first
# half — reboot; upgrade (the target version and the install
# diskSelector, 25d682bd) and join are the item's other pieces.
#
# WHAT A TALOS REBOOT DOES — read in Talos's own source, not assumed
# (review 44ef5a88 N3, review bcad9f0b B2). In v1.13.8, the release the
# tree's talosctl is (docs/runbooks/add-a-worker-node.md),
# Sequencer.Reboot in
# internal/app/machined/pkg/runtime/v1alpha1/v1alpha1_sequencer.go has
# NO cordon-and-drain phase: CordonAndDrainNode runs in Shutdown,
# Upgrade and a graceful Reset only, so no PodDisruptionBudget is ever
# consulted. The default (non-force) reboot runs StopAllPods
# (v1alpha1_sequencer_tasks.go), which FIRST triggers the kubelet's
# graceful node shutdown through Talos's logind mock — 30 s, the last
# 10 s for critical pods, Talos's kubelet defaults, which nothing in the
# tree overrides — then stops the services and reboots. The kubelet
# records every pod but a static one Failed, and Failed is terminal: its
# controller replaces it under a NEW name, a DaemonSet's on this node
# once its kubelet is back, a ReplicaSet's or StatefulSet's wherever the
# scheduler can place it, and the old pod stays listed here as Failed.
# A static pod's mirror keeps its name: the kubelet starts it again
# from its manifest. The car this repairs first claimed a drain and
# refused on budgets; on a schedulable node Longhorn holds every
# instance-manager budget at 0 until a cordon, so it refused every node
# Longhorn runs on and could never reboot cp-1 or cp-3 (review
# 44ef5a88's blocking finding). Then it waited on pods by NAME, so every
# reboot of a node a DaemonSet runs on — every node — read as not back
# after 1200 s (review bcad9f0b B2). The plan now judges what a reboot
# breaks, and the read-back judges each pod by its owner.
#
# THE SHAPE is design 17835005's, as shutdown-node's and node-converge's:
# the verb file declares requires_approval and names plan-a-node-reboot
# as its plan_verb, so the runner renders this script's --plan onto the
# request's approve step, runs the write only after a passkey on the
# approvers list signs those bytes, and hands it sha256 of the SIGNED
# plan. The write re-renders — every check below runs again — and
# reboots nothing unless today's plan hashes to the signed one.
#
# THE BOUND is cluster-node-lib.sh's, never a parameter: a node the
# estate registry declares once, not retired, with a Talos role
# (node_require_talos, before any door opens) and one IPv4 address, and
# the cluster agreeing on its address AND its kind (node_agree_cluster).
# Then, refusing (exit 78) unless it holds:
#
#   * Longhorn (node_longhorn_volumes): no volume ATTACHED on another
#     node keeps its only healthy replica here — its engine would lose
#     every replica it has while this node is down, on a node that is not
#     rebooting. A last replica of a volume attached HERE stops with the
#     node and its workload, and is listed, not refused.
#   * a control plane, etcd's quorum without it: every OTHER control-plane
#     Node reads Ready=True (the item's own example); the membership read
#     from every control plane that answers agrees, the node is a voting
#     member (by hostname, which Talos sets to the node name), and the
#     voting members whose `etcd status` answers with no errors, the node
#     itself left out, are at least a quorum (floor(voting / 2) + 1).
#
# THE PLAN (stdout; sha256 on stderr as `plan-sha256:`) names the node,
# its registry role and address, the Node's uid, its BOOT ID, its cordon
# and Ready condition, the Talos version it runs, the one command, every
# pod the reboot stops and which of them the read-back waits on (N1),
# the Longhorn node and each volume with a healthy replica here, the
# quorum read — how many control planes answered the membership and
# which did not (N7), each member, its health, the control planes'
# Ready, and the count after the reboot — and what happens if the node
# does not come back (N4). No clock, no raft index, no database size, no
# restart count: two renders of one true state are byte-identical. The
# pods are in the bytes on purpose: on a schedulable node they change as
# work is scheduled, and a write whose pods moved since the signature is
# refused rather than stopping a pod nobody approved (cordon-node a
# worker first to hold the set still). The boot id is in the bytes too:
# a reboot changes it, so a second run of an applied plan re-renders to
# other bytes and is refused — at most once, so no approval is spent
# twice.
#
# THE WRITE prints the plan (the capture before the act) and runs
# `talosctl -n <address> reboot --wait=false` through the ops_talosctl
# door — the default mode; never force or powercycle. `--wait=false`
# because the door bounds talosctl inside its container, and this script
# does its own waiting, reading the effect rather than a progress stream.
#
# THE EFFECT IS READ BACK (N2, N5). Every BOSS_REBOOT_POLL_S (default 10)
# up to BOSS_REBOOT_WAIT_S (default 1200, inside the verb's 1800 s timeout
# so the verdict is this script's, not the runner's kill): the Node's
# boot id, Ready condition and cordon, the Talos version through the
# door, a control plane's own etcd member, the Longhorn node's Ready,
# the volumes the plan read healthy, and the pods the plan read Running
# and Ready, each judged by its OWNER, never its name (review bcad9f0b
# B2): a DaemonSet's by a Running and Ready pod of that DaemonSet on the
# node; any other controller's (a ReplicaSet's, a StatefulSet's) by its
# count of Running and Ready pods, wherever they run, back at the count
# the plan read; a static pod's mirror by its name. A Job's pod and a pod
# no controller owns are not replaced, so the plan names them and the
# read-back does not wait on them. Only when the boot id differs from the signed one, the Node
# reads Ready=True with the cordon the plan signed (Talos uncordons on
# boot only a node it cordoned itself, so a node cordoned before stays
# cordoned, and one that was schedulable must come back schedulable),
# Talos answers with the version it ran before, the member answers with
# no errors, the Longhorn node is Ready again, every one of those volumes
# reads healthy (rebuilt) and every one of those pods is back by its
# owner's measure, on TWO consecutive reads, is the line the verb file declares as
# `effect` printed — a node back early that drops a status later is not
# an effect (review be5ba8f7's lesson). Otherwise the run exits 1 saying
# the node is NOT proven back, naming what each read said and the way
# back.
#
# Exit 78 is a refusal (the request was wrong or no longer true); exit 1
# a step that failed, including a read that could not look.
set -uo pipefail

ME=reboot-node
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/forge/cluster-node-lib.sh
. "$HERE/cluster-node-lib.sh"

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 1 ] || node_refuse "usage: reboot-node.sh --plan <node> — the plan takes the node and nothing else"
    NODE="$1"
else
    [ $# -eq 2 ] || node_refuse "usage: reboot-node.sh <node> <plan-sha256> — this reboots only an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-node-reboot verb)"
    NODE="$1"
    [[ "$2" =~ ^[0-9a-f]{64}$ ]] || node_refuse "the plan hash must be 64 hex characters, got '$2'"
    APPROVED="$2"
fi
node_check_id "$NODE"
command -v jq >/dev/null 2>&1 || node_fail "jq is not on PATH — the registry cannot be read, and no evidence is not a Talos node"

WAIT_S="${BOSS_REBOOT_WAIT_S:-1200}"
POLL_S="${BOSS_REBOOT_POLL_S:-10}"
case "${WAIT_S:-empty}${POLL_S:-empty}" in
    *[!0-9]*) node_fail "BOSS_REBOOT_WAIT_S and BOSS_REBOOT_POLL_S must be whole seconds, got '$WAIT_S' and '$POLL_S'" ;;
esac

WORK="$(mktemp -d)" || node_fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT
LH=longhorn-system

# talos_tag <address> — the Server Tag `talosctl version` reports, on
# stdout; returns 1 with the reason on stdout when Talos does not answer
# or answers no tag.
talos_tag() {
    local tag
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    if ! $T -n "$1" version < /dev/null > "$WORK/version.out" 2> "$WORK/version.err"; then
        printf 'silent: %s' "$(tr '\n' ' ' < "$WORK/version.err" | cut -c1-200)"
        return 1
    fi
    tag="$(awk '/^Server:/ {s = 1} s && $1 == "Tag:" {print $2; exit}' "$WORK/version.out")"
    [ -n "$tag" ] || { printf 'answered no Server Tag'; return 1; }
    printf '%s' "$tag"
}

# member_status <address> <member id> — "healthy" when `talosctl etcd
# status` at <address> answers a row for <member id> whose last column is
# the learner flag (an empty ERRORS column); otherwise what it said.
member_status() {
    local row last
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    if ! $T -n "$1" etcd status < /dev/null > "$WORK/estatus.out" 2> "$WORK/estatus.err"; then
        printf 'silent: %s' "$(tr '\n' ' ' < "$WORK/estatus.err" | cut -c1-160)"
        return 0
    fi
    row="$(awk -v id="$2" 'NR > 1 && $2 == id {print; exit}' "$WORK/estatus.out")"
    [ -n "$row" ] || { printf 'answered no row for member %s' "$2"; return 0; }
    last="$(awk '{print $NF}' <<< "$row")"
    case "$last" in
        true | false) printf 'healthy' ;;
        *) printf 'reports errors: %s' "$(awk '{ for (i = 1; i <= NF; i++) if ($i == "true" || $i == "false") { s = ""; for (j = i + 1; j <= NF; j++) s = s (s == "" ? "" : " ") $j; print s; exit } }' <<< "$row" | cut -c1-160)" ;;
    esac
}

# lh_node_ready — Longhorn's own node object for $NODE: its Ready status
# (True, False, none) on stdout, or `absent` when Longhorn keeps no node
# of that name. Returns 1 with the reason on stdout when it could not look.
lh_node_ready() {
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if $K get nodes.longhorn.io "$NODE" -n "$LH" -o json --request-timeout=20s > "$WORK/lhnode.json" 2> "$WORK/lhnode.err"; then
        jq -r '(.status.conditions // []) | (if type == "object" then [.[]] else . end)
               | [.[] | select(.type == "Ready") | .status] | .[0] // "none"' "$WORK/lhnode.json" 2>/dev/null \
            || { printf 'unread: nodes.longhorn.io %s would not parse' "$NODE"; return 1; }
    elif grep -q NotFound "$WORK/lhnode.err"; then
        printf 'absent'
    else
        printf 'unread: %s' "$(tr '\n' ' ' < "$WORK/lhnode.err" | cut -c1-200)"
        return 1
    fi
}

# read_quorum — read the control planes and etcd into $WORK/cps (name ip
# ready, sorted), $WORK/members (id hostname learner, sorted),
# $WORK/health (id hostname learner status, one line each) and
# $WORK/silent (each control plane that did not answer the membership,
# and why), and set VIEWS to how many did. Fails (exit 1) when it could
# not look at all; refuses (78) when the views disagree. A control plane
# that does not answer is NAMED in the plan, never skipped in silence
# (review 44ef5a88 N7): its member's status then reads silent, and the
# quorum count takes it as not healthy.
read_quorum() {
    local name ip
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if ! $K get nodes -l node-role.kubernetes.io/control-plane -o json --request-timeout=20s \
            > "$WORK/cps.json" 2> "$WORK/cps.err"; then
        node_fail "could not read the control-plane Nodes: $(tr '\n' ' ' < "$WORK/cps.err") — a quorum nobody read is a guess, so there is no plan"
    fi
    jq -r '.items[] | [.metadata.name,
            ([(.status.addresses // [])[] | select(.type == "InternalIP") | .address] | .[0] // "none"),
            ([(.status.conditions // [])[] | select(.type == "Ready") | .status] | .[0] // "none")] | @tsv' \
        "$WORK/cps.json" 2> "$WORK/cps.jq" | LC_ALL=C sort > "$WORK/cps" \
        || node_fail "the control-plane Nodes would not parse: $(tr '\n' ' ' < "$WORK/cps.jq")"
    [ -s "$WORK/cps" ] || node_fail "the cluster lists no control-plane Node — etcd's quorum cannot be read, so there is no plan"
    : > "$WORK/members"
    : > "$WORK/silent"
    VIEWS=0
    while IFS=$'\t' read -r name ip _; do
        if ! [[ "$ip" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]]; then
            echo "control plane $name did not answer etcd members: its Node reports no InternalIP" >> "$WORK/silent"
            continue
        fi
        # shellcheck disable=SC2086
        if ! $T -n "$ip" etcd members < /dev/null > "$WORK/m.out" 2> "$WORK/m.err"; then
            echo "control plane $name did not answer etcd members: $(tr '\n' ' ' < "$WORK/m.err" | cut -c1-160)" >> "$WORK/silent"
            continue
        fi
        # Six columns a row: NODE ID HOSTNAME PEER-URLS CLIENT-URLS LEARNER.
        if ! awk 'NR > 1 && NF > 0 { if (NF != 6 || $2 !~ /^[0-9a-f]+$/ || ($6 != "true" && $6 != "false")) exit 1; print $2, $3, $6 }' \
                "$WORK/m.out" | LC_ALL=C sort > "$WORK/m.view"; then
            node_fail "etcd members at $name ($ip) did not answer in the six-column shape this reads (NODE ID HOSTNAME PEER-URLS CLIENT-URLS LEARNER): $(head -c 400 "$WORK/m.out" | tr '\n' '|')"
        fi
        if [ ! -s "$WORK/m.view" ]; then
            echo "control plane $name did not answer etcd members: it listed no member" >> "$WORK/silent"
            continue
        fi
        if [ "$VIEWS" -eq 0 ]; then
            cp "$WORK/m.view" "$WORK/members"
        elif ! cmp -s "$WORK/m.view" "$WORK/members"; then
            node_refuse "etcd membership read at $name ($ip) — $(tr '\n' ';' < "$WORK/m.view") — differs from another control plane's — $(tr '\n' ';' < "$WORK/members"). Members that disagree about who is a member are no quorum to reboot against"
        fi
        VIEWS=$((VIEWS + 1))
    done < "$WORK/cps"
    [ "$VIEWS" -gt 0 ] || node_fail "no control plane answered etcd members — a quorum nobody read is a guess, so there is no plan: $(tr '\n' ';' < "$WORK/silent")"
    : > "$WORK/health"
    local id host learner mip st
    while read -r id host learner; do
        mip="$(awk -F'\t' -v n="$host" '$1 == n {print $2}' "$WORK/cps")"
        if [ -z "$mip" ]; then
            st="no control-plane Node named $host"
        else
            st="$(member_status "$mip" "$id")"
        fi
        printf '%s %s %s %s\n' "$id" "$host" "$learner" "$st" >> "$WORK/health"
    done < "$WORK/members"
}

# PODJQ — two jq definitions the plan and the read-back share: `up`, a
# pod Running and Ready; `okey`, its controller as <ns>/<kind>/<name>
# ("" when none owns it). One reading, so the count the plan signs and
# the count the read-back compares with it cannot be counted two ways.
PODJQ='def up: (.status.phase // "") == "Running"
        and ([(.status.conditions // [])[] | select(.type == "Ready") | .status] | .[0] // "") == "True";
    def okey: ([.metadata.ownerReferences[]? | select(.controller != false)] | .[0] // null) as $o
        | if $o == null then "" else "\(.metadata.namespace)/\($o.kind)/\($o.name)" end;'

# VLINE — one Longhorn volume of node_longhorn_volumes, as the plan and
# the refusal both print it.
# shellcheck disable=SC2016 # jq's own $-variables, not the shell's
VLINE='"volume \(.name) (\(if .pvc != "" then "pvc \(.pvc), " else "" end)\(if .attached != "" then "attached to \(.attached)" else .state end), robustness \(.robustness))"'

# --- the plan ---------------------------------------------------------------
render() {
    node_agree_cluster "$NODE"
    local uid boot ready cordoned tag lhn nstop nvols
    uid="$(jq -r '.metadata.uid // "none"' "$WORK/node.json")"
    boot="$(jq -r '.status.nodeInfo.bootID // ""' "$WORK/node.json")"
    [ -n "$boot" ] || node_fail "the Node $NODE reports no status.nodeInfo.bootID — without it a reboot cannot be told from no reboot, so there is no plan"
    ready="$(jq -r '[(.status.conditions // [])[] | select(.type == "Ready") | .status] | .[0] // "none"' "$WORK/node.json")"
    cordoned="$(node_unschedulable)"
    tag="$(talos_tag "$NODE_ADDRESS")" \
        || node_fail "Talos at $NODE_ADDRESS does not answer its version ($tag) — a node whose Talos API is silent cannot take a graceful reboot, so there is no plan"

    # The pods the reboot stops — every one on the node (N1) — and how
    # the read-back judges each back, by its OWNER (review bcad9f0b B2;
    # the header says why): `by` is name (a static pod's mirror), node (a
    # DaemonSet's: a Ready pod of it on $NODE), count (any other
    # controller's: its Ready pods anywhere, back at `ready`, read now from
    # the cluster's pods), or job / none, which nothing replaces, so they
    # are named and not waited on. Only a pod Running and Ready now is
    # waited on.
    node_pods "$NODE" \
        || node_fail "could not read the pods on $NODE ($NODE_ERR) — a reboot whose pods nobody read is a guess, so there is no plan"
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    $K get pods -A -o json --request-timeout=30s > "$WORK/allpods.json" 2> "$WORK/allpods.err" \
        || node_fail "could not read the cluster's pods ($(tr '\n' ' ' < "$WORK/allpods.err" | cut -c1-200)) — a controller's Ready count nobody read is a guess, so there is no plan"
    jq -c --slurpfile sel "$WORK/pods.sel" --slurpfile all "$WORK/allpods.json" "$PODJQ"'
            [$all[0].items[] | select(up) | okey] as $ready
            | [.items[] | {ref: "\(.metadata.namespace)/\(.metadata.name)", up: up}] as $here
            | [$sel[0][] | . as $p
               | ([$here[] | select(.ref == $p.ref) | .up] | .[0] // false) as $u
               | ($p.owner | split(" ")) as $ow
               | ($ow[1:] | join(" ")) as $on
               | (if $p.owner == "static mirror pod" then "name"
                  elif $p.owner == "no owner" then "none"
                  elif $ow[0] == "Job" then "job"
                  elif $ow[0] == "DaemonSet" then "node"
                  else "count" end) as $by
               | {ref: $p.ref, owner: $p.owner, ns: $p.ns, kind: $ow[0], name: $on, by: $by,
                  ready: (if $by == "count" then ([$ready[] | select(. == "\($p.ns)/\($ow[0])/\($on)")] | length) else null end),
                  wait: ($u and $by != "job" and $by != "none"),
                  why: (if $by == "job" then "the pod of a Job is not restarted"
                        elif $by == "none" then "no controller owns it, so nothing replaces it"
                        else "not Running and Ready now" end)}]' \
        "$WORK/pods.json" > "$WORK/podplan.json" 2> "$WORK/podplan.err" \
        || node_fail "the pod list for $NODE would not parse: $(tr '\n' ' ' < "$WORK/podplan.err")"
    nstop="$(jq 'length' "$WORK/podplan.json")"

    # Longhorn: what a reboot takes offline, judged the one way
    # node-status reads it.
    lhn="$(lh_node_ready)" \
        || node_fail "could not read Longhorn's node $NODE ($lhn) — a reboot whose storage nobody read is a guess, so there is no plan"
    node_longhorn_volumes "$NODE" \
        || node_fail "could not read Longhorn's volumes ($NODE_ERR) — a reboot whose storage nobody read is a guess, so there is no plan"
    local stranded
    stranded="$(jq -r --arg n "$NODE" ".[] | select(.last and .attached != \"\" and .attached != \$n) | $VLINE" "$WORK/lhvols.json" | tr '\n' ';')"
    [ -z "$stranded" ] \
        || node_refuse "a Longhorn volume attached on another node keeps its only healthy replica on $NODE — $stranded — its engine would lose every replica it has while $NODE reboots. Rebuild a replica elsewhere (or detach it) first; node-status $NODE names them. Nothing was rebooted"
    nvols="$(jq 'length' "$WORK/lhvols.json")"

    read_quorum
    local voting quorum healthy after member others ncps
    ncps="$(wc -l < "$WORK/cps" | tr -d ' ')"
    voting="$(awk '$3 == "false"' "$WORK/health" | wc -l | tr -d ' ')"
    quorum=$((voting / 2 + 1))
    healthy="$(awk '$3 == "false" && $4 == "healthy"' "$WORK/health" | wc -l | tr -d ' ')"
    member="$(awk -v n="$NODE" '$2 == n {print $1; exit}' "$WORK/health")"
    if [ "$NODE_ROLE" = talos-control-plane ]; then
        [ -n "$member" ] \
            || node_refuse "$NODE is a control plane and no etcd member carries its hostname — a control plane this cannot place in the membership is not one it can prove quorum without"
        awk -v n="$NODE" '$2 == n && $3 == "false" {f = 1} END {exit !f}' "$WORK/health" \
            || node_refuse "$NODE's etcd member $member is a learner — promote or remove it by hand first; this verb reboots a voting member or a worker"
        others="$(awk -F'\t' -v n="$NODE" '$1 != n && $3 != "True" {print $1 " Ready=" $3}' "$WORK/cps" | tr '\n' ';')"
        [ -z "$others" ] \
            || node_refuse "another control plane is not Ready ($others) — rebooting $NODE now would leave etcd and the API server on fewer nodes than the plan can vouch for. Nothing was rebooted"
        after="$(awk -v n="$NODE" '$3 == "false" && $4 == "healthy" && $2 != n' "$WORK/health" | wc -l | tr -d ' ')"
        [ "$after" -ge "$quorum" ] \
            || node_refuse "without $NODE, $after of $voting voting etcd member(s) answer healthy, and quorum is $quorum — the reboot would break it. $(awk '$4 != "healthy" {$3 = ""; print}' "$WORK/health" | tr '\n' ';')"
    fi
    echo "plan: reboot-node"
    echo "node: $NODE"
    echo "address: $NODE_ADDRESS"
    echo "estate role: $NODE_ROLE"
    echo "kubernetes node uid: $uid"
    echo "boot id: $boot"
    echo "cordoned: $([ "$cordoned" = true ] && echo yes || echo no)"
    echo "kubernetes Ready: $ready"
    echo "talos version: $tag"
    echo "command: talosctl -n $NODE_ADDRESS reboot --wait=false — Talos's default reboot. It drains nothing and no disruption budget is consulted: its Reboot sequence (read in Talos v1.13.8, v1alpha1_sequencer.go) has no cordon-and-drain phase, which only Shutdown, Upgrade and a graceful Reset run. It stops every pod on $NODE, first through the kubelet's graceful node shutdown (30 s, the last 10 s for critical pods), and reboots, so controller-owned pods are terminated and replaced under new names. Never the force or powercycle mode."
    echo
    echo "== pods the reboot stops ($nstop) — the kubelet's graceful shutdown leaves each Failed but a static pod, so controller-owned pods are terminated and replaced under new names: a DaemonSet's on $NODE once it is back, any other's wherever the scheduler can place it =="
    if [ "$nstop" -eq 0 ]; then echo "none"; else
        jq -r --arg n "$NODE" '.[] | "pod \(.ref) (\(.owner)) — "
            + (if (.wait | not) then "not read back: \(.why)"
               elif .by == "name" then "read back Running and Ready by its name: its kubelet starts it again from its manifest"
               elif .by == "node" then "read back: a Running and Ready pod of \(.kind) \(.name) on \($n), under a new name"
               else "read back: \(.kind) \(.name) at \(.ready) Running and Ready pod(s) again, wherever they run" end)' \
            "$WORK/podplan.json"
    fi
    echo
    echo "== longhorn =="
    case "$lhn" in
        absent) echo "longhorn node: none named $NODE — Longhorn keeps no disk here" ;;
        *) echo "longhorn node $NODE: Ready=$lhn" ;;
    esac
    echo "volumes with a healthy replica on $NODE ($nvols):"
    if [ "$nvols" -eq 0 ]; then echo "none"; else
        jq -r --arg n "$NODE" ".[] | $VLINE + \" — \" + (if .robustness == \"healthy\" then \"read back healthy\" else \"not read back: robustness \(.robustness) now\" end) + (if .last then \"; its only healthy replica: offline until \(\$n) is back\" else \"\" end)" "$WORK/lhvols.json"
    fi
    echo
    echo "== etcd quorum =="
    echo "etcd membership: read at $VIEWS of $ncps control planes, every view the same"
    cat "$WORK/silent"
    echo "voting members: $voting, quorum: $quorum, answering healthy now: $healthy"
    awk '{ s = $4; for (i = 5; i <= NF; i++) s = s " " $i; print "member " $1 " (" $2 (($3 == "true") ? ", learner" : "") "): " s }' "$WORK/health"
    awk -F'\t' '{print "control plane " $1 " (" $2 "): Ready=" $3}' "$WORK/cps"
    if [ "$NODE_ROLE" = talos-control-plane ]; then
        echo "without $NODE ($member): $after of $voting voting members answer healthy, quorum $quorum — holds"
    else
        echo "$NODE is a worker and no etcd member; the reboot does not touch the quorum"
    fi
    # N4: the way back from a node that does not return. A reboot installs
    # nothing, so a "rollback target" would name nothing to roll to.
    echo
    echo "== if it does not come back =="
    echo "if $NODE does not come back: a reboot installs nothing, so there is no version to roll back to — it runs Talos $tag and boots it again. The way back is a hand at its console (its Talos dashboard, or its power); talos-get $NODE machinestatus reads its stage once its Talos API answers."
    if [ "$NODE_ROLE" = talos-control-plane ]; then
        echo "meanwhile: etcd keeps its quorum on the $after other healthy voting member(s) (quorum $quorum), and the API server answers from the other control planes."
    fi
    echo "meanwhile: the controller-owned pods above are replaced as soon as the kubelet's graceful shutdown leaves them Failed — a ReplicaSet's or StatefulSet's wherever the scheduler can place it, a DaemonSet's only on $NODE once it is back — and a pod that can run only on $NODE (a static pod, or one its volume or affinity holds there) waits for it."
    echo "meanwhile: if the system of record's API goes dark, the forge's cluster-watchdog, which reads it from outside, rolls deploy/boss to the last converged build after its dark limit (three checks by default) only when the dark deployment is another build, and otherwise alerts that hands are needed."
}

# The registry first, so a node with no Talos role is refused before any
# door opens.
node_read_registry "$NODE"
node_require_talos "$NODE"
node_door
T="$(ops_talosctl)"
render > "$WORK/plan"
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"

if [ "$PLAN" -eq 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write --------------------------------------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    node_refuse "today's plan for $NODE (above) hashes to $HASH, not the approved plan $APPROVED — the node, its boot id, its cordon, its Talos version, its Ready condition, the pods on it, its Longhorn volumes or etcd's quorum moved since the plan was signed (or this plan already ran). Nothing was rebooted; render and approve it again"
fi
cat "$WORK/plan"
echo
BOOT="$(jq -r '.status.nodeInfo.bootID' "$WORK/node.json")"
CORDON="$(node_unschedulable)"
TAG="$(sed -n 's/^talos version: //p' "$WORK/plan")"
MEMBER="$(awk -v n="$NODE" '$2 == n {print $1; exit}' "$WORK/health")"
LHN="$(sed -n "s/^longhorn node $NODE: Ready=//p" "$WORK/plan")"
jq -c '[.[] | select(.wait)]' "$WORK/podplan.json" > "$WORK/wait.pods"
NPODS="$(jq 'length' "$WORK/wait.pods")"
jq -r '.[] | select(.robustness == "healthy") | .name' "$WORK/lhvols.json" > "$WORK/wait.vols"
echo "reboot-node: plan $APPROVED still holds — rebooting $NODE ($NODE_ADDRESS)"

# shellcheck disable=SC2086 # T is one line the door prints to be word-split
if ! $T -n "$NODE_ADDRESS" reboot --wait=false < /dev/null > "$WORK/reboot.out" 2> "$WORK/reboot.err"; then
    sed 's/^/    /' "$WORK/reboot.err" >&2
    node_fail "talosctl -n $NODE_ADDRESS reboot failed (its words above) — $NODE was NOT rebooted by this run"
fi
sed 's/^/    /' "$WORK/reboot.out"
echo "reboot-node: talosctl accepted the reboot of $NODE — reading it back (up to ${WAIT_S}s: the Node's boot id, Ready condition and cordon, the Talos version$([ -n "$MEMBER" ] && echo ", etcd member $MEMBER"), Longhorn, and $NPODS pod(s), each by its owner)"

# --- the read-back ------------------------------------------------------------
yesno() { [ "$1" = true ] && echo yes || echo no; }
start="$(date -u +%s)"
boot="not read yet"; k8s="not read yet"; cordon="not read yet"; talos="not read yet"; etcd="not a member"
lhn="not read yet"; vols_bad="not read yet"; pods_bad="not read yet"
held=0
while :; do
    # shellcheck disable=SC2086
    if $K get node "$NODE" -o json --request-timeout=20s > "$WORK/back.json" 2> "$WORK/back.err"; then
        boot="$(jq -r '.status.nodeInfo.bootID // "none"' "$WORK/back.json")"
        k8s="$(jq -r '[(.status.conditions // [])[] | select(.type == "Ready") | .status] | .[0] // "none"' "$WORK/back.json")"
        cordon="$(jq -r 'if .spec.unschedulable == true then "true" else "false" end' "$WORK/back.json")"
    else
        boot="unread"
        k8s="unread: $(tr '\n' ' ' < "$WORK/back.err" | cut -c1-200)"
        cordon="unread"
    fi
    # A Talos that does not answer is named, never read as a version:
    # the comparison with $TAG below then cannot hold.
    if ! talos="$(talos_tag "$NODE_ADDRESS")"; then
        talos="not answering ($talos)"
    fi
    [ -n "$MEMBER" ] && etcd="$(member_status "$NODE_ADDRESS" "$MEMBER")"
    # Longhorn's node, when the plan read it Ready.
    if [ "$LHN" = True ]; then
        lhn="$(lh_node_ready)" || lhn="$lhn"
    fi
    # The volumes the plan read healthy, each healthy again (rebuilt).
    if [ ! -s "$WORK/wait.vols" ]; then
        vols_bad="none"
    # shellcheck disable=SC2086
    elif $K get volumes.longhorn.io -n "$LH" -o json --request-timeout=30s > "$WORK/vback.json" 2> "$WORK/vback.err"; then
        vols_bad="$(jq -r --rawfile want "$WORK/wait.vols" '
                ($want | split("\n") | map(select(. != ""))) as $w
                | [.items[] | {key: .metadata.name, value: (.status.robustness // "unread")}] | from_entries as $r
                | [$w[] | select(($r[.] // "absent") != "healthy") | "\(.) (\($r[.] // "absent"))"] | join(", ")' \
            "$WORK/vback.json" 2>/dev/null || echo "unread: the volume list would not parse")"
        vols_bad="${vols_bad:-none}"
    else
        vols_bad="unread: $(tr '\n' ' ' < "$WORK/vback.err" | cut -c1-200)"
    fi
    # The pods the plan read Running and Ready, each back by its owner's
    # measure (the plan's `by`), read from the cluster's pods: a replaced
    # pod has a new name, and a ReplicaSet's may run on another node.
    if [ "$NPODS" -eq 0 ]; then
        pods_bad="none"
    # shellcheck disable=SC2086
    elif $K get pods -A -o json --request-timeout=30s > "$WORK/pback.json" 2> "$WORK/pback.err"; then
        pods_bad="$(jq -r --arg n "$NODE" --slurpfile want "$WORK/wait.pods" "$PODJQ"'
                [.items[] | select(up)] as $up
                | [$want[0][] | . as $w | "\($w.ns)/\($w.kind)/\($w.name)" as $k
                   | if $w.by == "name" then
                         ([$up[] | select(.spec.nodeName == $n and "\(.metadata.namespace)/\(.metadata.name)" == $w.ref)] | length) as $c
                         | if $c > 0 then empty else "\($w.ref) (not Running and Ready on \($n) by its name)" end
                     elif $w.by == "node" then
                         ([$up[] | select(.spec.nodeName == $n and okey == $k)] | length) as $c
                         | if $c > 0 then empty else "\($w.ref) (no Running and Ready pod of \($w.kind) \($w.name) on \($n))" end
                     else
                         ([$up[] | select(okey == $k)] | length) as $c
                         | if $c >= $w.ready then empty else "\($w.ref) (\($w.kind) \($w.name) at \($c) of \($w.ready) Running and Ready)" end
                     end] | join(", ")' \
            "$WORK/pback.json" 2>/dev/null || echo "unread: the pod list would not parse")"
        pods_bad="${pods_bad:-none}"
    else
        pods_bad="unread: $(tr '\n' ' ' < "$WORK/pback.err" | cut -c1-200)"
    fi
    elapsed=$(( $(date -u +%s) - start ))
    if [ "$boot" != "$BOOT" ] && [ "$boot" != unread ] && [ "$boot" != none ] \
            && [ "$k8s" = True ] && [ "$cordon" = "$CORDON" ] && [ "$talos" = "$TAG" ] \
            && { [ -z "$MEMBER" ] || [ "$etcd" = healthy ]; } \
            && { [ "$LHN" != True ] || [ "$lhn" = True ]; } \
            && [ "$vols_bad" = none ] && [ "$pods_bad" = none ]; then
        held=$((held + 1))
        if [ "$held" -ge 2 ]; then
            case "$LHN" in
                True) lh_said="Ready" ;;
                "") lh_said="absent" ;;
                *) lh_said="not Ready before" ;;
            esac
            echo "reboot-node: $NODE rebooted — read back: boot id $BOOT became $boot, Kubernetes Ready=True on two reads ${POLL_S}s apart, cordoned $(yesno "$CORDON") as before, Talos API answers at $TAG, etcd $([ -n "$MEMBER" ] && echo "member $MEMBER healthy" || echo "not a member: a worker"), longhorn node $lh_said, $(wc -l < "$WORK/wait.vols" | tr -d ' ') volume(s) healthy, $NPODS pod(s) back Ready (after ${elapsed}s)"
            exit 0
        fi
    else
        held=0
    fi
    if [ "$elapsed" -ge "$WAIT_S" ]; then
        case "$cordon" in true | false) cordon_said="$(yesno "$cordon")" ;; *) cordon_said="$cordon" ;; esac
        node_fail "talosctl accepted the reboot of $NODE, and after ${elapsed}s it is NOT proven back: boot id $boot (was $BOOT), Kubernetes Ready=$k8s, cordoned $cordon_said (was $(yesno "$CORDON")), Talos API $talos (was $TAG), etcd $etcd, longhorn node $([ "$LHN" = True ] && echo "Ready=$lhn" || echo "not read back"), volumes not healthy: $vols_bad, pods not back: $pods_bad. It ran Talos $TAG before this reboot, and a reboot installs nothing, so the way back is a hand at its console if it is not back; read its stage with talos-get $NODE machinestatus and what holds it with node-status $NODE"
    fi
    sleep "$POLL_S"
done
