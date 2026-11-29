#!/usr/bin/env bash
# READ-ONLY current worker/gate scheduling observations (2b7c78f8).
# All Pods are read, including those not yet assigned to any node.
# This is not an alarm writer, and host wall time is only sample time.
set -uo pipefail
ME=check-pod-scheduling
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$HERE/cluster-node-lib.sh"
[ $# -eq 2 ] || node_refuse 'usage: check-pod-scheduling.sh <node> <minutes>'
NODE="$1"
MINUTES="$2"
node_check_id "$NODE"
[[ "$MINUTES" =~ ^[1-9][0-9]{0,8}$ ]] || node_refuse 'minutes must be one positive integer (at most nine digits)'
command -v python3 >/dev/null 2>&1 || node_fail 'python3 is unavailable; scheduling is UNKNOWN'
command -v jq >/dev/null 2>&1 || node_fail 'jq is unavailable; scheduling is UNKNOWN'
WORK="$(mktemp -d)" || node_fail 'cannot make scratch directory'
trap 'rm -rf "$WORK"' EXIT
node_read_registry "$NODE"
case "$NODE_ROLE" in talos-*) ;; *) node_refuse 'target is not a Talos node' ;; esac
node_door >&2
START="$(date -u +%Y-%m-%dT%H:%M:%SZ)" || node_fail 'sample clock is UNKNOWN'
node_get "$NODE"
# Ordinary kubectl get reassembles a generic List and drops its RV and
# cursor. Fixed raw collection reads retain the API server's typed list
# and completeness witness. No user URL or assigned-node filter enters
# these paths. A remaining continue token is UNKNOWN, never partial data.
for resource in pods jobs persistentvolumeclaims persistentvolumes; do
    case "$resource" in
        pods) path=/api/v1/namespaces/boss-dev/pods ;;
        jobs) path=/apis/batch/v1/namespaces/boss-dev/jobs ;;
        persistentvolumeclaims) path=/api/v1/namespaces/boss-dev/persistentvolumeclaims ;;
        persistentvolumes) path=/api/v1/persistentvolumes ;;
    esac
    # shellcheck disable=SC2086 # ops_kubectl prints a command prefix
    if ! $K get --raw "$path" --request-timeout=30s > "$WORK/$resource.json" 2> "$WORK/read.err"; then
        node_fail "$resource could not be read; scheduling is UNKNOWN: $(cat "$WORK/read.err")"
    fi
done
END="$(date -u +%Y-%m-%dT%H:%M:%SZ)" || node_fail 'sample clock is UNKNOWN'
# Decode the original documents once, strictly. jq aggregation would
# silently collapse duplicate object keys before the parser saw them.
python3 "$HERE/pod-scheduling.py" "$NODE" "$MINUTES" "$START" "$END" \
    "$WORK/node.json" "$WORK/pods.json" "$WORK/jobs.json" \
    "$WORK/persistentvolumeclaims.json" "$WORK/persistentvolumes.json"
