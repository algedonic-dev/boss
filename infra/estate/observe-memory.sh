#!/usr/bin/env bash
# observe-memory — each cluster node's memory errors over the last hour,
# by module, corrected and uncorrected, read from its kernel log through
# the Talos API from OUTSIDE the cluster (backlog a954fcb4).
#
# WHY. w-3 logged corrected memory errors for hours on 2026-12-27 and
# nothing in BOSS said so; a session found them while looking for the
# cause of damaged database indexes (ba63cdcd). The kernel had written
# every one down. talos-node-health can read them, when somebody asks.
#
# WHAT IS COUNTED, in two forms the kernel writes:
#   EDAC   `EDAC MC1: 1 CE memory read error on <module> (channel:0 ...`
#          CE is corrected, UE is uncorrected; the number is how many the
#          line stands for, and a line saying 0 still stands for one.
#   APEI   the firmware's own records, `{78}[Hardware Error]: ...`, and
#          the unnumbered ones BERT replays from the boot before. Counted
#          only when the record says `section_type: memory error`: other
#          hardware errors are not this reading's. `event severity`
#          corrected is corrected; recoverable and fatal are uncorrected.
# One fault can be written in both forms. A record is taken for an EDAC
# line's fault, and not counted again, only when the two have the same
# severity, are at most 2 seconds apart, and are not known to name two
# modules: a driver's label counts sockets and channels and holds a #, so
# it cannot be compared with the firmware's name; any other label can. One
# line answers for as many records as the errors it stands for. Every
# other record is a fault of its own (review aacabf22 F1).
#
# THE WINDOW is the last MEMORY_WINDOW_MIN minutes (60) of each log, not
# the whole log: a count over the whole log never comes down until the
# node restarts, so its alarm could never clear. More than zero corrected
# errors in the window IS a rising count. The hour spans four of the
# forge's fifteen-minute passes, so one burst is seen by three of them.
#
# UNREAD IS NEVER ZERO. A node whose log cannot be read has null counts
# and `unread` saying why. A log that reaches back less than
# MEMORY_MIN_COVER_MIN minutes (20) with no boot line in it shows the
# errors it holds and no zero: a noisy log has overwritten what this pass
# was to read. So a severity it shows none of is null, whatever it shows
# of the other, and `unread` says why (review aacabf22 F2).
# A count from a log that does not span the window is a floor, and
# `log_from` says where the log begins.
#
# WHAT IT CANNOT SEE: a machine whose memory or firmware reports no
# errors at all reads the same as a clean one.
#
# WHAT IT POSTS. One `node-memory` observation per run, every node
# `kubectl get nodes` lists. NOT RETAINED when the record is dark: the
# next pass reads the same hour again.
#
# Env: JOBS_API (required to post; from /etc/boss/sor.env),
#      BOSS_OPS_DIR / BOSS_TALOSCTL / BOSS_TALOS_TIMEOUT_S (ops-credentials.sh),
#      MEMORY_WINDOW_MIN, MEMORY_MIN_COVER_MIN, BOSS_OBSERVE_WORK
#      (scratch; default a mktemp -d of its own).
#
# `--print` reads and prints the observation instead of posting it.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
. "$here/observe-lib.sh"
# shellcheck source=/dev/null
. "$here/ops-credentials.sh"

mode=post
case "${1:-}" in
    --print) mode=print ;;
    '') ;;
    *) echo "usage: observe-memory.sh [--print]" >&2; exit 2 ;;
esac
[[ "$mode" == print ]] || : "${JOBS_API:?JOBS_API is required to post (it comes from /etc/boss/sor.env)}"

WINDOW="${MEMORY_WINDOW_MIN:-60}"
COVER="${MEMORY_MIN_COVER_MIN:-20}"
if [[ -n "${BOSS_OBSERVE_WORK:-}" ]]; then
    WORK="$BOSS_OBSERVE_WORK"; mkdir -p "$WORK"
else
    WORK="$(mktemp -d)" || exit 1
    trap 'rm -rf "$WORK"' EXIT
fi
# Talos prints each line's time in UTC, ISO 8601, so text order is time
# order and awk needs no clock.
since=$(date -u -d "$WINDOW minutes ago" +%Y-%m-%dT%H:%M:%S) || exit 1
cover=$(date -u -d "$COVER minutes ago" +%Y-%m-%dT%H:%M:%S) || exit 1

# The node list, as the cluster states it, bounded as observe-nodefs.sh
# bounds it: no list is no observation, and the silence sweep names the
# series if that lasts.
if ! $(ops_kubectl) get nodes -o json --request-timeout=20s >"$WORK/nodes.json" 2>"$WORK/nodes.err" \
    || [[ "$(jq -r '.items | type' "$WORK/nodes.json" 2>/dev/null)" != array ]]; then
    echo "observe-memory: REFUSED — could not list the cluster's nodes through $(ops_kubeconfig): $(tr '\n' ' ' <"$WORK/nodes.err" | cut -c1-400)" >&2
    exit 1
fi

# One kernel log in; tab-separated rows out: `L <lines> <first time>
# <booted 0|1>`, then `M <module> <corrected> <uncorrected>` per module.
count_errors() {
    LC_ALL=C awk -v since="$since" '
        function clean(module) {
            gsub(/[\t ]+/, " ", module); sub(/^ /, "", module); sub(/ $/, "", module)
            return module
        }
        function add(kind, module, n) {
            module = clean(module)
            if (module == "") module = "module not named"
            seen[module] = 1; count[kind, module] += n
        }
        # Seconds, for a difference: days by the civil calendar.
        function secs(t,    y, m) {
            y = substr(t, 1, 4) + 0; m = substr(t, 6, 2) + 0
            if (m < 3) { y--; m += 12 }
            return (365 * y + int(y / 4) - int(y / 100) + int(y / 400) + int((153 * (m - 3) + 2) / 5) + substr(t, 9, 2)) * 86400 \
                + substr(t, 12, 2) * 3600 + substr(t, 15, 2) * 60 + substr(t, 18)
        }
        # Whether EDAC line j can be the fault of the record at `t` on
        # `module`: see WHAT IS COUNTED.
        function twin(j, kind, t, module,    apart) {
            if (ekind[j] != kind || eleft[j] < 1) return 0
            apart = etime[j] - t
            if (apart > 2 || apart < -2) return 0
            return elabel[j] == "" || module == "" || elabel[j] ~ /#/ || elabel[j] == module
        }
        match($0, /\[[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[^]]*\]: /) {
            at = substr($0, RSTART + 1, RLENGTH - 4)
            msg = substr($0, RSTART + RLENGTH)
            lines++
            if (first == "") first = at
            if (msg ~ /^Linux version /) booted = 1
            if (at < since) next
            if (msg ~ /^EDAC [^ ]+: [0-9]+ (CE|UE) /) {
                split(msg, w, " ")
                n = w[3] + 0; if (n < 1) n = 1
                label = ""
                if (i = index(msg, " on ")) {
                    label = substr(msg, i + 4)
                    if (i = index(label, " (")) label = substr(label, 1, i - 1)
                }
                lines_edac++
                ekind[lines_edac] = w[4]; etime[lines_edac] = secs(at)
                eleft[lines_edac] = n; elabel[lines_edac] = clean(label)
                add(w[4], label, n)
                next
            }
            if (msg ~ /^(\{[0-9]+\})?\[Hardware Error\]: /) {
                if (msg ~ /^\{/) id = substr(msg, 1, index(msg, "}"))
                else { if (msg ~ /event severity: /) replayed++; id = "replayed" replayed + 0 }
                if (msg ~ /event severity: /) { record[++records] = id; when[id] = secs(at); severity[id] = msg; sub(/.*event severity: */, "", severity[id]); sub(/[^a-z].*/, "", severity[id]) }
                if (msg ~ /section_type: memory error/) memory[id] = 1
                if (msg ~ /DIMM location: /) { place[id] = msg; sub(/.*DIMM location: */, "", place[id]) }
            }
        }
        END {
            for (r = 1; r <= records; r++) {
                id = record[r]
                kind = severity[id] == "corrected" ? "CE" : (severity[id] == "recoverable" || severity[id] == "fatal") ? "UE" : ""
                if (!(id in memory) || kind == "") continue
                for (j = 1; j <= lines_edac; j++) if (twin(j, kind, when[id], clean(place[id]))) break
                if (j <= lines_edac) eleft[j]--
                else add(kind, place[id], 1)
            }
            printf "L\t%d\t%s\t%d\n", lines, first, booted
            for (m in seen) printf "M\t%s\t%d\t%d\n", m, count["CE", m], count["UE", m]
        }' "$1"
}

: >"$WORK/rows.jsonl"
while IFS="$(printf '\t')" read -r id address; do
    [[ -n "$id" ]] || continue
    unread="" partial="" lines=0 first="" booted=0
    # ONE address literal, or talosctl is never called: `-n` takes a comma
    # list as several targets and proxies a hostname to whatever it
    # resolves to (review of 4327d1a3, finding 2).
    if [[ "$address" == "-" ]]; then
        unread="the node lists no InternalIP to reach its Talos API at"
    elif ! [[ "$address" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ || "$address" =~ ^[0-9A-Fa-f]{0,4}(:[0-9A-Fa-f]{0,4}){2,7}$ ]]; then
        unread="its InternalIP ($(printf '%s' "$address" | cut -c1-80)) is not one IPv4 or IPv6 address literal, so the Talos API was not asked"
    elif ! $(ops_talosctl) -n "$address" dmesg </dev/null >"$WORK/$id.dmesg" 2>"$WORK/$id.err"; then
        unread="talosctl -n $address dmesg failed: $(tr '\n' ' ' <"$WORK/$id.err" | cut -c1-300)"
    elif ! count_errors "$WORK/$id.dmesg" >"$WORK/$id.counts"; then
        unread="the kernel log of $address could not be parsed"
    else
        IFS="$(printf '\t')" read -r _ lines first booted < <(grep '^L' "$WORK/$id.counts")
        if [[ "$lines" == 0 ]]; then
            unread="talosctl -n $address dmesg returned no line with a time"
        elif [[ "$booted" == 0 && "$first" > "$cover" ]]; then
            partial="its kernel log reaches back only to $first, less than $COVER minutes, so no error in it is no evidence"
            grep -q '^M' "$WORK/$id.counts" || unread="$partial"
        fi
    fi
    if [[ -n "$unread" ]]; then
        echo "no memory reading for $id: $unread"
        jq -cn --arg id "$id" --arg address "$address" --arg unread "$unread" \
            '{ id: $id, address: (if $address == "-" then null else $address end),
               corrected: null, uncorrected: null, unread: $unread }' >>"$WORK/rows.jsonl"
    else
        grep '^M' "$WORK/$id.counts" | jq -cRn --arg id "$id" --arg address "$address" --arg from "$first" --arg partial "$partial" '
            def shown: if . == 0 and $partial != "" then null else . end;
            [inputs | split("\t") | { module: .[1][0:120], corrected: (.[2] | tonumber), uncorrected: (.[3] | tonumber) }]
            | sort_by(-.uncorrected, -.corrected, .module)
            | { id: $id, address: $address, log_from: $from,
                corrected: (map(.corrected) | add // 0 | shown),
                uncorrected: (map(.uncorrected) | add // 0 | shown),
                modules: .[0:16] }
            | if .corrected == null or .uncorrected == null then .unread = $partial else . end' >"$WORK/$id.row"
        cat "$WORK/$id.row" >>"$WORK/rows.jsonl"
        jq -r '"  \(.id) (\(.address)): corrected=\(.corrected) uncorrected=\(.uncorrected)"' "$WORK/$id.row"
    fi
done < <(jq -r '(.items // [])[]
                | [ .metadata.name,
                    ([(.status.addresses // [])[] | select(.type == "InternalIP") | .address] | .[0] // "-") ]
                | @tsv' "$WORK/nodes.json")

observation=$(jq -cs --argjson window "$WINDOW" '{
    observed_at: (now | todate),
    observer: "boss-estate-observe-memory",
    scope: "node-memory",
    window_minutes: $window,
    nodes: .
}' "$WORK/rows.jsonl")

if [[ "$mode" == print ]]; then
    printf '%s\n' "$observation"
    exit 0
fi
post_observation "$observation"
