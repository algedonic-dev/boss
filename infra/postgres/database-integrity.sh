#!/usr/bin/env bash
# database-integrity.sh — one tick of the database's check of itself
# (backlog 8eb77136): read the recorded checks and ask database-integrity.py,
# beside this, whether one is owed. Exit 75 says yes, with `rows=yes|no` on
# the last line; the CronJob then runs the check through boss-chore.sh. Exit
# 0 says none is owed yet, and 1 that this tick could not tell.
#
# A TICK THAT CANNOT TELL IS A FAILURE (2026-12-27). Until then each one said
# "not yet" and exited 0: the read below handed curl a header file whose name
# did not exist and an identity that was not JSON, so for its first day the
# check ran every five minutes, was green, and had never read the database.
# Nothing in the estate reads a failed CronJob but the backup's, so the exit
# code alone tells nobody. The first tick of an hour that cannot tell also
# records itself through boss-chore.sh, and the rule that files damage files
# that RED line as one item while none is open. A jobs API that is down
# cannot be told so; the cluster watchdog is what sees that.
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
bin=${BOSS_CHORE_BIN:-/usr/local/bin}
kind=maintenance-database-integrity
minute=${BOSS_DUE_MINUTE:-$(date -u +%M)}
# A deploy takes the jobs API away for about a minute, so a tick asks again
# for three before it says it cannot tell.
#
# EVERY READ AND WAIT OF THE TICK SHARES THESE SECONDS (review 8ae11cc2,
# 2026-12-27). Until then each read had 20 of its own and the window was
# looked at only between whole attempts, so one begun at second 175 could
# still be reading at second 422, past the next tick, which the CronJob then
# skips. `record` is kept back for saying so on a packet: five requests, 20
# seconds each. With a second for each `timeout -k` that is 282 of the 300 to
# the next tick, and the rest is for the pod to start (held by
# the_database_checks_itself_for_damage.rs). An owed check is longer than that
# on purpose, and no other tick runs beside it.
window=${BOSS_DUE_WINDOW_S:-180}
record=${BOSS_DUE_RECORD_S:-100}
pause=${BOSS_DUE_PAUSE_S:-15}
ends=$((${EPOCHREALTIME/[!0-9]/} + window * 1000000))
: "${BOSS_JOBS_URL:?database-integrity: BOSS_JOBS_URL is not set}"

# Who boss-maintenance-wrap.sh signs as, in its words: the server reads JSON
# and refuses a bare id with 400.
BOSS_USER='{"id":"automation:maintenance-timer","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}'
# shellcheck source=infra/lib/secret-header.sh
. "$bin/lib/secret-header.sh"
# shellcheck source=infra/lib/jq.sh
. "$bin/lib/jq.sh"
# MT_HDR is curl's whole argument, `@<file>`: never put another @ before it.
machine_token_header MT_HDR "$BOSS_JOBS_URL"

# Seconds left of the window, $1 at most. Under a tenth is none: curl and
# timeout both read 0 as no limit.
left() {
    local us=$((ends - ${EPOCHREALTIME/[!0-9]/}))
    [ "$us" -ge 100000 ] || return 1
    [ "$us" -le $(($1 * 1000000)) ] || us=$(($1 * 1000000))
    printf '%d.%06d' $((us / 1000000)) $((us % 1000000))
}
# Each of these prints its answer, or says why there is none and returns 1.
# A refused connect is not waited out here: the loop below asks again.
get() {
    local out rc=0 most
    most=$(left 20) || { echo "GET $1 was not sent: the ${window}s to ask in were over"; return 1; }
    out=$(BOSS_API_RETRY_DEADLINE=0 "$bin/boss-api-curl.sh" -sS --max-time "$most" -w '\n%{http_code}' \
        -H "x-boss-user: $BOSS_USER" ${MT_HDR:+-H "$MT_HDR"} "$BOSS_JOBS_URL$1") || rc=$?
    if [ "$rc" -ne 0 ] || [ "${out##*$'\n'}" != 200 ]; then
        out=${out##*$'\n'}
        echo "GET $1 answered HTTP ${out:-none} (curl exit $rc)"
        return 1
    fi
    printf '%s\n' "${out%$'\n'*}"
}
# The list has no step metadata, so each packet is read whole. Twelve is more
# than a week of them: one a week, one a start, one an hour while one fails.
packets() {
    local page ids id one all=
    page=$(get "/api/jobs?kind=$kind&status=closed&limit=12") || { echo "$page"; return 1; }
    { jq_doc_text "$page" && ids=$(jq -r '.data[].id' <<<"$page"); } \
        || { echo "the list of recorded checks is not one"; return 1; }
    for id in $ids; do
        one=$(get "/api/jobs/$id") || { echo "$one"; return 1; }
        all+=$one$'\n'
    done
    jq -s 'map(.data // .)' <<<"$all" || { echo "a recorded check is not JSON"; return 1; }
}
due() {
    local read most rc=0
    read=$(packets) || { echo "database integrity: the recorded checks could not be read: $read"; return 1; }
    most=$(left "$window") || { echo "database integrity: the database was not asked: the ${window}s to ask in were over"; return 1; }
    timeout -k 1 "$most" python3 -B "$here/database-integrity.py" --due <<<"$read" || rc=$?
    case "$rc" in 124 | 137) echo "database integrity: the database did not answer before the ${window}s to ask in were over" ;; esac
    return "$rc"
}

last='' before=
while :; do
    rc=0
    said=$(due) || rc=$?
    case "$rc" in 0 | 75) printf '%s\n' "$said"; exit "$rc" ;; esac
    said=${said##*$'\n'}
    said=${said:-database integrity: asking whether a check is owed ended $rc}
    # The attempt the window cuts short must not hide what the ones before it
    # were told.
    [ "$said" = "$last" ] || { before=$last; last=$said; }
    # No attempt is begun with under a second left after the wait.
    rest=$(left "$window") || break
    [ "${rest%.*}" -gt "${pause%.*}" ] || break
    echo "$said; asking again" >&2
    sleep "$pause"
done
said="$last${before:+ (before that: $before)}"
echo "$said"
case "$minute" in
    0[0-4])
        BOSS_WRAP_MAX_TIME=20 BOSS_STEP_MAX_TIME=20 timeout -k 1 "$record" \
            "$bin/boss-chore.sh" "$kind" "Database damage check" -- bash -c 'printf "%s\n" "$1"; exit 1' - \
            "RED check:unread not-checked: nothing could say in ${window}s whether a check is owed, so none runs. $said" \
            || { [ "$?" -ne 124 ] || echo "database integrity: the packet that says so was not finished in ${record}s"; }
        # any other status is the RED line's; this tick failed either way
        ;;
esac
exit 1
