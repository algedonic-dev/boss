#!/usr/bin/env bash
# volume-data-locality.sh — turn ONE Longhorn volume's spec.dataLocality
# off, through a rendered plan a passkey signs. The ops verbs
# `plan-a-volume-data-locality` (--plan) and `disable-volume-data-locality`.
#
#   volume-data-locality.sh --plan <volume>
#   volume-data-locality.sh <volume> <plan-sha256>
#
# WHY IT EXISTS (backlog 8f4ddc51, design 0af363eb, David 2026-12-31).
# /work (boss-dev/boss-dev-work) is a one-replica volume whose locality is
# best-effort, so Longhorn wants its replica on the node its pod runs on.
# The pod moved to w-4 on 2026-12-30, whose only disk is tagged `scratch`,
# which an untagged volume may not use, so Longhorn holds a second replica
# it can place nowhere (condition LocalReplicaSchedulingFailure, "tags not
# fulfilled"). Both acts David approved refuse on it: the expansion ("actual
# replica roster disagrees") and move-volume-replica, which also refuses a
# volume that follows its pod. No door wrote this field.
#
# WHAT LONGHORN DOES (v1.11.3 source, read 2026-12-31). An attached volume
# may go from best-effort to disabled (validator.go
# validateDataLocalityUpdate refuses only strict-local). Once it is
# disabled, cleanupFailedToScheduleReplicas (volume_controller.go) deletes
# each replica with no node, never healthy, that carries a
# hardNodeAffinity, unless an eviction is requested on any replica. This
# script deletes nothing: if Longhorn leaves that replica, it says so.
#
# THE BOUND: one pvc-<uuid> volume, attached and healthy, not migrating,
# best-effort now; exactly numberOfReplicas replicas healthy and active on
# a disk each; every other replica unplaced, never healthy and bound to one
# node, the shape Longhorn deletes; no replica failed, rebuilding, being
# deleted or asked to leave. Turning locality ON is not offered: it can
# start a rebuild and delete a replica.
#
# THE WRITE is one JSON patch: a test of the uid, of the replica count and
# locality as read, and that the volume is still attached, healthy and not
# migrating, then spec.dataLocality. So a migration or a detach that starts
# after the read refuses the write (review a3b6feed); a read-back could only
# report it. The API server applies the patch to the stored object, .status
# included; were it hidden, its tests would fail and refuse the write. No resourceVersion is tested, for lh_holds'
# reason. The replicas are other objects, so no test here can hold them; a
# failed one shows as robustness. After it is sent a failure names what was
# observed, as volume-node-selector.sh's do. THE EFFECT is read back for up
# to 90 s: locality disabled, the volume attached, healthy and not
# migrating, and its replicas exactly the healthy ones the plan signed.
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
ME=disable-volume-data-locality
refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
SENT=
INSPECT='inspect the live volume by rendering plan-a-volume-data-locality before any fresh approval'
unread() {
    case "$SENT" in
    failed) fail "the patch's outcome is UNKNOWN — it failed and then $*; $INSPECT";;
    acknowledged) fail "the patch was ACKNOWLEDGED but its effect is NOT proven — $*; $INSPECT";;
    esac
    fail "CANNOT ANSWER — $*; no evidence is not a pass"
}
MODE=write
if [ "${1-}" = --plan ]; then
    MODE=plan
    ME=plan-a-volume-data-locality
    shift
    [ $# -eq 1 ] || refuse 'usage: volume-data-locality.sh --plan <volume>'
else
    [ $# -eq 2 ] || refuse 'usage: volume-data-locality.sh <volume> <plan-sha256> — this applies only an APPROVED plan'
    [[ "$2" =~ ^[0-9a-f]{64}$ ]] || refuse 'the approved plan hash must be 64 lowercase hex characters'
    APPROVED="$2"
fi
VOL="$1"
[[ "$VOL" =~ ^pvc-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] \
    || refuse "the volume must be one pvc-<uuid> Longhorn volume, got '$VOL'"
command -v jq >/dev/null 2>&1 || fail 'jq is not on PATH'
WAIT_S="${BOSS_VOLUME_DATA_LOCALITY_WAIT_S:-90}"
case "${WAIT_S:-empty}" in *[!0-9]*) fail 'BOSS_VOLUME_DATA_LOCALITY_WAIT_S must be whole seconds';; esac
[ "$WAIT_S" -le 90 ] || fail 'the read-back wait is bounded to 90 seconds'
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
# One read of the volume and its replicas, as facts.json. Every field a
# bound or the plan reads must be there with its type.
look() {
    get volume.json volumes.longhorn.io "$VOL" -n "$LH" -o json
    jq_doc_file "$WORK/volume.json" && jq -e --arg v "$VOL" '.metadata.name == $v
        and (.metadata.uid | type == "string" and length > 0)
        and (.spec.numberOfReplicas | type == "number" and . > 0)
        and ((.spec.dataLocality // "") | IN("", "disabled", "best-effort", "strict-local"))
        and ((.spec.migrationNodeID // "") | type == "string")
        and ((.status.currentMigrationNodeID // "") | type == "string")
        and (.status.state | type == "string") and (.status.robustness | type == "string")
        and (.status.currentNodeID | type == "string")' "$WORK/volume.json" >/dev/null \
        || unread "volume $VOL did not read as one Longhorn volume with a replica count, a data locality and a state"
    get replicas.json replicas.longhorn.io -n "$LH" -l "longhornvolume=$VOL" -o json
    jq_doc_file "$WORK/replicas.json" && jq -e --arg v "$VOL" '.items | type == "array" and all(
        (.metadata.name | type == "string" and length > 0) and .spec.volumeName == $v
        and (.spec.active | type == "boolean")
        and ([.spec.nodeID, .spec.diskID, .spec.healthyAt, .spec.failedAt, .spec.hardNodeAffinity] | all(type == "string"))
        and ((.spec.evictionRequested // false) | type == "boolean"))' "$WORK/replicas.json" >/dev/null \
        || unread "the replicas of $VOL did not read with a node, a disk and their health"
    jq -n --slurpfile v "$WORK/volume.json" --slurpfile r "$WORK/replicas.json" '
        $v[0] as $V
        | [$r[0].items[] | {name: .metadata.name, node: .spec.nodeID, disk: .spec.diskID,
              wants: .spec.hardNodeAffinity, evicting: (.spec.evictionRequested // false),
              kind: (if .metadata.deletionTimestamp then "being deleted"
                     elif .spec.failedAt != "" then "failed"
                     elif .spec.healthyAt != "" and .spec.active and .spec.nodeID != "" and .spec.diskID != "" then "healthy"
                     elif .spec.healthyAt == "" and .spec.nodeID == "" and .spec.hardNodeAffinity != "" then "unplaced"
                     else "rebuilding, inactive or not readable as healthy" end)}]
        | sort_by(.name) as $rows
        | {uid: $V.metadata.uid, count: $V.spec.numberOfReplicas,
           locality: (if ($V.spec.dataLocality // "") == "" then "disabled" else $V.spec.dataLocality end),
           migrating: ([$V.spec.migrationNodeID, $V.status.currentMigrationNodeID] | any((. // "") != "")),
           state: $V.status.state, robustness: $V.status.robustness, on: $V.status.currentNodeID,
           claim: "\($V.status.kubernetesStatus.namespace // "unread")/\($V.status.kubernetesStatus.pvcName // "unread")",
           healthy: [$rows[] | select(.kind == "healthy")], unplaced: [$rows[] | select(.kind == "unplaced")],
           other: [$rows[] | select(.kind != "healthy" and .kind != "unplaced")],
           evicting: [$rows[] | select(.evicting) | .name]}' > "$WORK/facts.json" \
        || unread 'the volume and its replicas could not be put together'
}
q() { jq -r "$1" "$WORK/facts.json"; }
look

[ "$(q .locality)" != disabled ] || refuse "$VOL already reads dataLocality disabled; an applied plan cannot run twice"
[ "$(q .locality)" = best-effort ] \
    || refuse "$VOL reads dataLocality $(q .locality); Longhorn changes that only on a detached volume, which this door never asks for"
[ "$(q .state)/$(q .robustness)/$(q .migrating)" = attached/healthy/false ] \
    || refuse "$VOL reads state $(q .state), robustness $(q .robustness), migrating $(q .migrating); this runs only on an attached, healthy volume that is not migrating"
[ "$(q '.evicting == []')" = true ] \
    || refuse "replica(s) $(q '.evicting | join(", ")') are asked to leave their disk; Longhorn then keeps an unplaced replica, so the effect could not follow"
[ "$(q '.other == []')" = true ] \
    || refuse "replica(s) neither healthy nor unplaced: $(q '[.other[] | "\(.name) (\(.kind))"] | join(", ")')"
[ "$(q '(.healthy | length) == .count')" = true ] \
    || refuse "$VOL declares $(q .count) replica(s) and has $(q '.healthy | length') healthy; this runs only when they agree"

{
    echo 'plan: disable-volume-data-locality'
    echo "volume: $VOL (uid $(q .uid)), claim $(q .claim), $(q .count) replica(s), attached on $(q .on)"
    echo 'dataLocality: best-effort -> disabled'
    echo '== healthy replicas (signed; kept) =='
    q '.healthy[] | "\(.name) on \(.node) disk \(.disk)"'
    echo '== unplaced replicas (signed; Longhorn deletes them, they hold no data) =='
    q 'if .unplaced == [] then "none" else .unplaced[] | "\(.name): on no node, wanted \(.wants), never healthy" end'
    echo 'effect: the volume no longer follows its pod. No healthy replica is moved, detached or deleted; a pod on another node reads its data over the network.'
    echo "command: one JSON patch of volumes.longhorn.io/$VOL, testing its uid, replica count and dataLocality as read at apply time and that it is still attached, healthy and not migrating, and setting spec.dataLocality to disabled. This script deletes nothing."
    echo 'inverse: none is offered here. Turning locality on can start a rebuild and delete a replica.'
} > "$WORK/plan"
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"
if [ "$MODE" = plan ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi
[ "$HASH" = "$APPROVED" ] || refuse "today's plan hashes to $HASH, not signed plan $APPROVED; re-render and approve it again; nothing was patched"
cat "$WORK/plan"
echo "$ME: plan $APPROVED still holds — setting dataLocality of $VOL to disabled"
SIGNED='["numberOfReplicas", "dataLocality", "migrationNodeID"]'
STANDS='["state", "robustness", "currentMigrationNodeID"]'
cp "$WORK/volume.json" "$WORK/signed.json" && cp "$WORK/facts.json" "$WORK/was.json" \
    || unread 'the signed read could not be kept beside the patch'
PATCH="$(jq -c -n --slurpfile v "$WORK/signed.json" --argjson signed "$SIGNED" --argjson stands "$STANDS" "$LONGHORN_LEDGER_JQ"'
    lh_holds($v[0]; $signed)
    + [$stands[] as $k | {op: "test", path: "/status/\($k)", value: $v[0].status[$k]}]
    + [{op: "replace", path: "/spec/dataLocality", value: "disabled"}]')" \
    || unread 'the patch could not be written from the signed read; nothing was patched'
same_volume() {
    [ "$(q .uid)" = "$(jq -r .uid "$WORK/was.json")" ] \
        || unread "$VOL now reads uid $(q .uid), not the signed $(jq -r .uid "$WORK/was.json")"
}
# shellcheck disable=SC2086
if ! $K patch volumes.longhorn.io "$VOL" -n "$LH" --type=json -p "$PATCH" --request-timeout=20s 2> "$WORK/patch.err"; then
    cat "$WORK/patch.err" >&2
    SENT=failed
    answer=none
    grep -qE '^(The request is invalid|Error from server \((Invalid|Conflict|Forbidden|NotFound|BadRequest)\))' "$WORK/patch.err" \
        && answer=refused
    look
    same_volume
    jq -r -n --slurpfile was "$WORK/signed.json" --slurpfile now "$WORK/volume.json" --argjson signed "$SIGNED" \
        --argjson stands "$STANDS" --arg me "$ME" "$LONGHORN_LEDGER_JQ"'"\($me): read again after the failed patch: "
            + ([$stands[] as $k | [$was[0].status[$k], $now[0].status[$k]] | select(.[0] != .[1])
                | "status.\($k) \(.[0] | tojson) -> \(.[1] | tojson); "] | add // "") + lh_moved($was[0]; $now[0]; $signed)' >&2 \
        || echo "$ME: read again after the failed patch: which signed field moved could not be judged" >&2
    seen="at $(date -u +%H:%M:%SZ) $VOL read dataLocality $(q .locality)"
    if [ "$(q .locality)" = best-effort ]; then
        [ "$answer" = none ] || fail "the server REFUSED the compare-and-set patch (its answer is above), and $seen, as before: this approval did not change it; re-render plan-a-volume-data-locality before any further action"
        unread "no definite answer came back (the error is above) and $seen, as before; a request with no answer can still apply"
    fi
    unread "$seen, so this run cannot say whether that is its write or another's"
fi
SENT=acknowledged
start="$(date -u +%s)"
while :; do
    look
    same_volume
    kept="$(jq -n --slurpfile w "$WORK/was.json" --slurpfile f "$WORK/facts.json" '
        $f[0].locality == "disabled" and $f[0].state == "attached" and $f[0].robustness == "healthy" and $f[0].migrating == false
        and $f[0].healthy == $w[0].healthy and $f[0].unplaced == [] and $f[0].other == []')" \
        || unread 'the read-back could not be compared with the signed plan'
    if [ "$kept" = true ]; then
        echo "$ME: $VOL reads back dataLocality disabled, attached and healthy, on its $(q '.healthy | length') signed replica(s) alone"
        exit 0
    fi
    elapsed=$(($(date -u +%s) - start))
    [ "$elapsed" -lt "$WAIT_S" ] \
        || unread "${elapsed}s after the server accepted it, $VOL read dataLocality $(q .locality), state $(q .state), robustness $(q .robustness), migrating $(q .migrating), replicas $(q '[(.healthy + .unplaced + .other)[] | "\(.name) (\(.kind))"] | join(", ")'), not its signed healthy replica(s) alone; nothing was deleted here"
    sleep 5
done
