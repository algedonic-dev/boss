#!/usr/bin/env bash
# Bounded source collection only; no allocation inference or filesystem walk.
set -uo pipefail
ME=read-node-disk-evidence
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$HERE/cluster-node-lib.sh"
. "$HERE/../lib/jq.sh"
unread() { echo "$ME: CANNOT ANSWER — $*" >&2; exit 1; }
[ "$#" -eq 1 ] || node_refuse 'exactly one registered Talos node is required'
node_check_id "$1"
NODE="$1"
WORK="$(mktemp -d)" || unread 'cannot retain the observation'
trap 'rm -rf "$WORK"' EXIT
STARTED="$(date -u +%Y-%m-%dT%H:%M:%SZ)" || unread 'collection clock unavailable'
node_read_registry "$NODE"
node_require_talos "$NODE"
node_door
# Fixed GETs through the existing forge door. No CR path becomes an argv.
DOCUMENTS=()
read_doc() {
    local name="$1" code
    shift
    # shellcheck disable=SC2086
    $K "$@" --request-timeout=20s > "$WORK/$name.json" 2> "$WORK/$name.err"
    code=$?
    if [ "$code" -ne 0 ]; then
        cat "$WORK/$name.err" >&2
        unread "$name read failed (exit $code); identity, absence and bytes UNKNOWN"
    fi
    [ "$(wc -c < "$WORK/$name.json")" -le 1048576 ] || unread "$name exceeds1MiB; complete document unavailable"
    [ "$(wc -c < "$WORK/$name.err")" -le 1048576 ] || unread "$name stderr exceeds1MiB; complete evidence unavailable"
    # Preserve original bytes before jq's numeric/whitespace normalization.
    if ! base64 < "$WORK/$name.json" > "$WORK/$name.b64"; then
        unread "$name original bytes could not be encoded"
    fi
    if ! base64 < "$WORK/$name.err" > "$WORK/$name.err.b64"; then
        unread "$name original stderr could not be encoded"
    fi
    DOCUMENTS+=("$name")
}
read_doc node get node "$NODE" -o json
read_doc namespace get namespace longhorn-system -o json
read_doc manager_desired get daemonset longhorn-manager -n longhorn-system -o json
read_doc orphan_crd get customresourcedefinition orphans.longhorn.io -o json
# Ordinary get reassembles a generic List, losing the server's RV/cursor.
# Retain the fixed server list body; the parser refuses a partial collection.
read_doc orphans get --raw /apis/longhorn.io/v1beta2/namespaces/longhorn-system/orphans
read_doc longhorn_node get nodes.longhorn.io "$NODE" -n longhorn-system -o json
FINISHED="$(date -u +%Y-%m-%dT%H:%M:%SZ)" || unread 'collection clock unavailable'
for name in "${DOCUMENTS[@]}"; do
    jq_doc_file "$WORK/$name.json" || unread "$name is not exactly one complete JSON document"
done
if ! jq -ecn --arg node "$NODE" --arg address "$NODE_ADDRESS" \
    --arg started "$STARTED" --arg finished "$FINISHED" \
    --slurpfile node_doc "$WORK/node.json" --slurpfile namespace "$WORK/namespace.json" \
    --slurpfile manager "$WORK/manager_desired.json" --slurpfile crd "$WORK/orphan_crd.json" \
    --slurpfile orphans "$WORK/orphans.json" --slurpfile lhnode "$WORK/longhorn_node.json" \
    --rawfile node_b64 "$WORK/node.b64" --rawfile namespace_b64 "$WORK/namespace.b64" \
    --rawfile manager_b64 "$WORK/manager_desired.b64" --rawfile crd_b64 "$WORK/orphan_crd.b64" \
    --rawfile orphans_b64 "$WORK/orphans.b64" --rawfile lhnode_b64 "$WORK/longhorn_node.b64" \
    --rawfile node_err "$WORK/node.err.b64" --rawfile namespace_err "$WORK/namespace.err.b64" \
    --rawfile manager_err "$WORK/manager_desired.err.b64" --rawfile crd_err "$WORK/orphan_crd.err.b64" \
    --rawfile orphans_err "$WORK/orphans.err.b64" --rawfile lhnode_err "$WORK/longhorn_node.err.b64" \
    -f "$HERE/node-disk-evidence.jq" > "$WORK/result.json" 2> "$WORK/result.err"; then
    cat "$WORK/result.err" >&2
    unread 'fixed identity, served schema or complete collection did not match; attribution UNKNOWN'
fi
# Fail before the ops runner's102400-byte ceiling can keep a misleading prefix.
[ "$(wc -c < "$WORK/result.json")" -le 98304 ] || unread 'complete evidence exceeds96KiB; no truncated schema or partial success emitted'
cat "$WORK/result.json"
