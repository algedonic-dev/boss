#!/usr/bin/env bash
# weekly-usage.sh: what a seat's own provider account says it has used of
# its week (backlog fb2592ae; David, 2026-12-17: know when an account is
# "trending above a sustainable pace").
#
#   weekly-usage.sh claude <cli>               the CLI's own /usage report
#   weekly-usage.sh codex <conversation id>    codex's last recorded limits
#
# Prints {used_percent, resets_at, read_at, source}, the first three as an
# account pool's `subscription_weekly_usage` spells them, or prints nothing,
# says why on stderr and exits 1. NO ANSWER IS NOT ZERO: a report this file
# does not recognise is unread, never a guess.
#
# It costs no model call and reads no credential. Claude Code answers /usage
# itself (measured on 2.1.358, 2026-12-28: 2.6 s, no turn, 0 USD); an answer
# that took a turn is not that report. Its hooks are off, because the
# session-start hook files a work-session and this is not one. Codex writes
# its account's limits into its conversation file as it works, so that
# reading is as old as its last answer, and read_at says when.
set -u

fail() {
  echo "weekly-usage: $1" >&2
  exit 1
}

# This file's own age (backlog 0b36dd65): it runs from the main checkout.
# Warn on stderr and proceed, so stdout stays the reading alone.
here=$(dirname "$(readlink -f "$0")")
if [ -r "$here/door-freshness.sh" ]; then
  # shellcheck source=door-freshness.sh
  . "$here/door-freshness.sh"
  if stale=$(door_is_stale "$0"); then
    echo "weekly-usage: WARNING - $stale" >&2
  fi
fi

now=$(date -u +%s)
case ${1:-} in
  claude)
    source='claude /usage'
    answer=$(timeout --kill-after=5 20 "${2:?name the CLI}" -p /usage --output-format json \
      --no-session-persistence --settings '{"disableAllHooks":true}' </dev/null 2>/dev/null) ||
      fail 'the CLI gave no usage report'
    line=$(jq -r 'select(.local_command == "usage" and .num_turns == 0) | .result' <<<"$answer" 2>/dev/null |
      grep -m1 '^Current week (all models): ')
    shape='^Current week \(all models\): ([0-9]+(\.[0-9]+)?)% used .* resets ([A-Z][a-z][a-z]) ([0-9]{1,2})(, ([0-9]{4}))?, ([0-9]{1,2}(:[0-9]{2})?[ap]m) \(UTC\)$'
    [[ $line =~ $shape ]] || fail 'the usage report names no week this reader knows'
    used=${BASH_REMATCH[1]}
    day="${BASH_REMATCH[3]} ${BASH_REMATCH[4]}"
    year=${BASH_REMATCH[6]}
    at=${BASH_REMATCH[7]}
    resets=$(date -u -d "$day, ${year:-$(date -u -d "@$now" +%Y)} $at" +%s 2>/dev/null) || fail 'the reset is no date'
    # A report that names no year means the next such day.
    if [ -z "$year" ] && [ "$resets" -le "$now" ]; then
      resets=$(date -u -d "$day, $(($(date -u -d "@$now" +%Y) + 1)) $at" +%s 2>/dev/null) || fail 'the reset is no date'
    fi
    read_at=$now
    ;;
  codex)
    source='codex token_count'
    [[ ${2:-} =~ ^[0-9a-fA-F-]{36}$ ]] || fail 'no conversation to read'
    file=$(find "${CODEX_HOME:-$HOME/.codex}/sessions" -type f -name "rollout-*-$2.jsonl" 2>/dev/null | sort | tail -n 1)
    [ -n "$file" ] || fail "no conversation file for $2"
    # Judged as records, not as text: a conversation can quote one.
    read -r used resets read_at < <(tail -c 8000000 "$file" | grep -F '"rate_limits":{' | jq -Rr '
      fromjson? | select(.type == "event_msg" and .payload.type? == "token_count")
      | (.timestamp | sub("\\.[0-9]+Z$"; "Z") | fromdateiso8601) as $read
      | .payload.rate_limits | select(.limit_id == "codex")
      | [.primary, .secondary][] | select(.window_minutes? == 10080)
      | "\(.used_percent) \(.resets_at) \($read)"' 2>/dev/null | tail -n 1)
    [ -n "${read_at:-}" ] || fail 'the conversation records no weekly limit'
    ;;
  *) fail 'usage: weekly-usage.sh claude <cli> | codex <conversation id>' ;;
esac

# The bounds the account pool's own reading is held to, and a week that has
# ended says nothing about this one.
jq -cen --arg used "$used" --arg resets "$resets" --arg read "$read_at" --argjson now "$now" --arg source "$source" '
  ($used | tonumber) as $u | ($resets | tonumber) as $r | ($read | tonumber) as $a
  | select($u >= 0 and $u <= 100 and $a <= $now and $r > $now and $r - $a <= 604800)
  | {used_percent: $u, resets_at: ($r | todateiso8601), read_at: ($a | todateiso8601), source: $source}' 2>/dev/null ||
  fail "the reading is not one of the current week ($used% used, resets at $resets, read at $read_at)"
