#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
. "$root/infra/forge/cluster-deploy-lib.sh"
. "$root/infra/run-summary.sh"

curl() {
    case "${HEALTH_CASE:?}" in
        target) printf '{"status":"ok","capabilities":{"service":"boss-jobs-api","commit":"candidate"}}\n200' ;;
        old) printf '{"status":"ok","capabilities":{"service":"boss-jobs-api","commit":"previous"}}\n200' ;;
        empty) printf '\n200' ;;
        dark) return 7 ;;
        refused) printf '{}\n403' ;;
    esac
}

assert_equal() {
    if [ "$1" != "$2" ]; then
        printf 'expected %s, got %s\n' "$2" "$1" >&2
        exit 1
    fi
}

matches=$(HEALTH_CASE=target roll_window_probe 'http://fixture.invalid:7900' candidate 1)
case "$matches" in '' | *[!0-9]*) echo "expected an observed epoch, got $matches" >&2; exit 1 ;; esac
assert_equal "$(HEALTH_CASE=old roll_window_probe 'http://fixture.invalid:7900' candidate 1)" unrecovered
assert_equal "$(HEALTH_CASE=empty roll_window_probe 'http://fixture.invalid:7900' candidate 1)" unrecovered
assert_equal "$(HEALTH_CASE=dark roll_window_probe 'http://fixture.invalid:7900' candidate 1)" unrecovered
assert_equal "$(HEALTH_CASE=refused roll_window_probe 'http://fixture.invalid:7900' candidate 1)" refused
assert_equal "$(roll_window_count '["old","pruned"]' '["old","apply","patch"]')" 2
assert_equal "$(roll_window_count '' '["apply","patch"]')" unknown
assert_equal "$(roll_window_count '["old"]' '["old"]')" 0

ROLL_WINDOW_DIR=$(mktemp -d)
trap 'rm -rf "$ROLL_WINDOW_DIR"' EXIT
BOSS_RUN_SUMMARY_FILE="$ROLL_WINDOW_DIR/summary.json"
printf '%s\n' 1733328000 > "$ROLL_WINDOW_DIR/boss-playground.from"
printf '%s\n' 2 > "$ROLL_WINDOW_DIR/boss-playground.count"
roll_window_finish boss-playground roll_boss-playground_
jq_doc_file "$BOSS_RUN_SUMMARY_FILE"
jq -e '."roll_boss-playground_dark_to" == "unknown" and
    ."roll_boss-playground_dark_seconds" == "unknown"' "$BOSS_RUN_SUMMARY_FILE"

printf '%s\n' 1733328023 > "$ROLL_WINDOW_DIR/boss-playground.to"
roll_window_finish boss-playground roll_boss-playground_
jq_doc_file "$BOSS_RUN_SUMMARY_FILE"
jq -e '."roll_boss-playground_roll_namespace" == "boss-playground" and
    ."roll_boss-playground_dark_to" == "2024-12-04T16:00:23Z" and
    ."roll_boss-playground_dark_seconds" == "23" and
    ."roll_boss-playground_rollouts" == "2" and length == 5' "$BOSS_RUN_SUMMARY_FILE"

if roll_window_probe 'http://fixture.invalid:7900' candidate 1 "$ROLL_WINDOW_DIR/ended"; then
    echo 'a stopped observation reported a result' >&2
    exit 1
fi
