#!/bin/sh
# observe-units — the unit half of the host observation loop.
#
# observe-host.sh (beside this) records what the MACHINE is; this
# records what its UNITS are doing. It exists because of one night
# (packet 729329c6): the conductor went quiet and a CI-green train sat
# unmerged for 2+ hours with no signal anywhere — "is
# boss-train.service alive" was a question only a human with ssh could
# answer. Now it is a SoR read:
#   GET /api/estate/observations?scope=host-units
#
# Same design as the host observer, deliberately: observe and POST,
# never write anything; sh + jq, no python (directive 26d61c97). Per
# unit it records ActiveState, SubState, Result and ExecMainStatus,
# and for a unit that is not healthy, the last ~20 journal lines — the
# evidence rides the event, because by the time someone reads the
# observation the journal may have rotated, or the host may be the
# thing that is down.
#
# WHAT HEALTHY MEANS — derived from what systemd declares, never
# hardcoded per unit name:
#   - the unit file must be loaded (a not-found unit is a broken watch
#     list, and the watcher screams instead of skipping);
#   - ActiveState=failed is unhealthy, as is a non-success Result; a
#     non-zero ExecMainStatus is unhealthy only when systemd recorded no
#     Result, because Result=success over a nonzero status is a line
#     systemd was told to tolerate (backlog d08b7903);
#   - a .timer must be active (armed) — a disarmed timer is the same
#     quiet-conductor class, one hop earlier;
#   - a .service must be active unless Type=oneshot, whose resting
#     state between firings is inactive.
#
# Env: HOST_ID (required — must match the estate node row id),
#      JOBS_API (required),
#      UNITS   (optional, space-separated; overrides the derived roster
#      below — a hand run. Unset, the roster is derived, which is what
#      both hosts want: see THE ROSTER IS DERIVED),
#      OBSERVE_UNITS_INSTALLER (optional; the installer whose `rows` /
#      `roster` / `beyond-rows` modes the roster is derived from. Unset, boss-gcp's
#      infra/gcp/install-units.sh; the forge's unit points it at
#      infra/forge/install.sh, which prints its own UNITS list in the
#      same shape — backlog c98dcf38),
#      BOSS_NODE_ROLES (optional; set, it is the host's roles and no
#      registry read happens — a test, a hand run, `--roster`. Unset,
#      the roles are read off JOBS_API the way the converge reads them:
#      infra/estate/node-roles.sh).
#
# `--roster` prints the derived watch list and stops: no systemctl, no
# POST, no required env. The one question worth asking a host without
# changing it, the same shape as boss-gcp-converge.sh --resolve-remote.
# With no BOSS_NODE_ROLES it is the roster of a host declaring no roles
# (every row, as the installer installs); pass the roles to see a
# host's own.
#
# THE ALARM MUST NOT DEPEND ONLY ON THE API IT REPORTS TO (a7a19a1a).
# Every failure here is LOUD in two places: a failed POST or an
# unhealthy unit ends in stderr + a non-zero exit, so systemd shows a
# failed boss-estate-observe-units.service on the host itself, while
# the maintenance packet the timer opened stays unclosed on the SoR.
# Local half and remote half of the same alarm; losing the API costs
# only the remote one.
set -eu

# ---------------------------------------------------------------------
# THE ROSTER IS DERIVED, NOT WRITTEN TWICE.
#
# Until 2026-09-11 boss-gcp's roster was two unit names typed into
# boss-estate-observe-units.service, and that is what made this observer
# answer a smaller question than the one asked of it. The measured cost
# (backlog 68757702): "is boss-ml-inference-batch.timer installed on
# boss-gcp?" had no read path at all — gatewayd was not up there, and
# this observer watched TWO units, so every other unit on the host was
# outside what it watched BY CONSTRUCTION and its absence from a clean,
# confident observation said NOTHING. Reasoning from the tree instead
# produced the wrong answer ("never ran") against an ssh reading that
# showed it firing and FAILING nightly since 2026-08-17, 23 consecutive
# status=22; a correction had to be written onto a live alarm.
#
# So the roster comes from the installer, infra/gcp/install-units.sh —
# whose rows are infra/estate/roles.toml, the one place that knows what
# is installed on this host, re-run every half hour by
# infra/gcp/boss-gcp-converge.sh. Same tree, same commit: the watch list
# and the install list cannot disagree (CLAUDE.md §9a — and this is a
# collapse, not a pin, because the hand-written copy is gone). Until
# 2026-09-18 the rows were a TIMERS array scraped out of the bare-metal
# deploy script; that script is deleted (backlog e109bd71) and the
# installer's `rows` mode prints the same `<stem>:<dir>` shape from
# roles.toml, so nothing here scrapes shell.
#
# UNDER THIS HOST'S ROLES. The installer stopped installing every row on
# 2026-09-12: a host declares roles in the estate registry,
# infra/estate/roles.toml maps each role to its stems, `install-units.sh
# roster` says `in-role` / `not-in-role` per row, and the
# uninstall-not-in-role verb removes the rest. This observer kept
# scraping the whole list. The measured cost: the legacy-stack role left
# boss-gcp on 2026-09-15 and its ten chores were uninstalled the same
# day, so from 22:58Z every five-minute reading found 19 units
# `not-found`, 32 watched, and estate.alarm filed TWELVE urgent
# `unit_unhealthy:boss-gcp/...` packets into the operator's queue for
# units the tree says that host must not run. A not-found unit is a
# broken watch list, as the rule below says — and the watch list was
# broken here, not on the host. So the roster is the installer's own
# `roster` mode filtered to `in-role`, under the same roles read the
# converge makes (node-roles.sh): what a host installs and what its
# observer watches are one derivation, and a role that leaves takes its
# units out of both on the same tick.
#
# BOTH HALVES OF EACH PAIR, because they answer different questions and
# the 2026-09-10 failure needed both: the `.timer` says whether the unit
# is installed and armed, the `.service` says whether it ran and what it
# exited with. A oneshot at rest is already healthy by the rule above,
# so a quiet fleet stays quiet; a unit that exited 22 last night is the
# finding, carried with its last ~20 journal lines.
#
# A row whose source files are absent (`<stem>:missing`) is skipped, the
# same way install-units.sh SKIPs it: a unit the installer never installs
# would report not-found forever, which is a broken watch list, not a
# finding.
INSTALLER="${OBSERVE_UNITS_INSTALLER:-$(dirname "$0")/../gcp/install-units.sh}"

# WHAT IS DELIBERATELY NOT WATCHED, written down once each, the way
# gate.sh writes down what its pre-flight does not run. One entry, and
# an exclusion set that grows is a hand-written roster in disguise.
# (boss-deploy-confirm.timer, the bare-metal deploy's dead-man armed on
# demand rather than by the clock, was the second until the deploy path
# was deleted on 2026-09-18.)
#
# boss-estate-observe-units.service — this script. It exits non-zero
#   whenever anything it watches is unhealthy, so watching itself would
#   LATCH: the next reading sees its own failure and stays unhealthy
#   forever, long after the cause cleared. A dead observer posts nothing
#   at all, and estate.alarm's silence sweep is what notices that.
# estate-observe-units.service — the same script, as the forge names its
#   unit (infra/forge/, where units carry no boss- prefix; backlog
#   c98dcf38). The same latch, the same reason; one entry per spelling.
ROSTER_EXCLUDE="boss-estate-observe-units.service estate-observe-units.service"

derive_roster() {
    if [ ! -f "$INSTALLER" ]; then
        echo "observe-units: the watch roster is derived by the installer" >&2
        echo "    $INSTALLER" >&2
        echo "    and that file is not readable. REFUSING rather than falling back to a" >&2
        echo "    shorter list: a smaller roster answers a smaller question and looks" >&2
        echo "    exactly as confident, which is the defect this derivation replaced." >&2
        return 1
    fi
    _infra=$(cd "$(dirname "$INSTALLER")/.." && pwd)
    _rows=$(BOSS_REPO_ROOT="${BOSS_REPO_ROOT:-$(cd "$_infra/.." && pwd)}"         bash "$INSTALLER" rows 2>/dev/null | grep -E '^[a-z0-9-]+:[^:]+$') || _rows=""
    if [ -z "$_rows" ]; then
        echo "observe-units: $INSTALLER rows printed no <stem>:<dir> row — the mode failed" >&2
        echo "    or roles.toml names nothing. REFUSING; an empty roster is a config fault." >&2
        return 1
    fi
    # The installer's own answer to "which rows are this host's", under
    # BOSS_NODE_ROLES — the one derivation the `units` mode installs by
    # and the uninstall verb removes by. Unset roles read as every row,
    # exactly as the installer reads them. A `roster` mode that cannot
    # answer is a refusal, not a fallback to the whole list: a roster
    # wider than the host would file the same false alarms this fixes.
    _in_role=$(BOSS_REPO_ROOT="${BOSS_REPO_ROOT:-$(cd "$_infra/.." && pwd)}" \
        BOSS_NODE_ROLES="${BOSS_NODE_ROLES:-}" bash "$INSTALLER" roster 2>/dev/null \
        | sed -n 's/^in-role //p') || _in_role=""
    if [ -z "$_in_role" ]; then
        echo "observe-units: $INSTALLER roster named no in-role row for roles" >&2
        echo "    '${BOSS_NODE_ROLES:-}' — the mode failed or the roles map to nothing." >&2
        echo "    REFUSING; a roster that is not the installer's is the defect this" >&2
        echo "    derivation replaced (the 2026-09-15 false alarms)." >&2
        return 1
    fi
    _out=""
    for _row in $_rows; do
        _stem=${_row%%:*}
        _sub=${_row##*:}
        # Not this host's row: not installed here, removed by the
        # uninstall verb if it ever was, and not-found forever if watched.
        case "
$_in_role
" in
        *"
$_stem
"*) ;;
        *) continue ;;
        esac
        [ "$_sub" = "missing" ] && continue
        _src="$_infra"
        [ "$_sub" = "." ] || _src="$_infra/$_sub"
        [ -f "$_src/$_stem.service" ] && [ -f "$_src/$_stem.timer" ] || continue
        for _ext in timer service; do
            case " $ROSTER_EXCLUDE " in
            *" $_stem.$_ext "*) continue ;;
            esac
            _out="$_out $_stem.$_ext"
        done
    done
    # THE OPS-REQUEST RUNNER, WHERE THIS HOST RUNS ONE (backlog bf362f25).
    # It is not a roles.toml row — it fires every minute and its product
    # is packets, so boss-gcp-converges-itself.sh refuses it as one — and
    # so the rows above never reached it: on 2026-09-22/23 it was red
    # every minute on boss-gcp while this observer posted a clean reading
    # every five, and post-mortem 3c3b202c found no estate record of it
    # at all.
    #
    # AND EVERY OTHER UNIT THE INSTALLER PUTS BESIDE ITS PAIRS (backlog
    # 2eae38d4). Asking only whether the runner's pair was installed left
    # out what is installed WITH it: the waker, a long-running unit that
    # starts the runner the moment a request is filed, landed on the forge
    # on 2026-10-20 and that day's reading carried it as undeclared_units
    # — running, and judged by nothing — so a dead waker would have shown
    # only as ops-request queued_s drifting from ~10 s back toward ~33 s
    # while the timer kept every request moving. The forge's network-boot
    # daemons were the same shape, seen by nothing but the next converge.
    # So the installer's `beyond-rows` mode names them, asking each file
    # that installs one (install-ops-runner.sh --units, netboot.sh units)
    # under the same roles — never restated here — so a host outside the
    # ops-runner role, or under the dark-registry sentinel, watches no
    # runner, and boss-gcp, whose runner starts through the root tree's
    # launcher and so gets no waker, watches none. Empty is an answer: a
    # host with nothing beyond its pairs. A mode that fails is not.
    _rc=0
    _beyond=$(BOSS_REPO_ROOT="${BOSS_REPO_ROOT:-$(cd "$_infra/.." && pwd)}" \
        BOSS_NODE_ROLES="${BOSS_NODE_ROLES:-}" bash "$INSTALLER" beyond-rows 2>/dev/null) || _rc=$?
    if [ "$_rc" -ne 0 ]; then
        echo "observe-units: $INSTALLER beyond-rows exited $_rc, so what this host installs" >&2
        echo "    beside its pairs (the ops runner and its waker among them) cannot be asked." >&2
        echo "    REFUSING rather than watching less." >&2
        return 1
    fi
    for _u in $_beyond; do
        case "$_u" in
        *[!A-Za-z0-9@._-]*) ;;
        ?*.service | ?*.timer)
            case " $ROSTER_EXCLUDE " in
            *" $_u "*) ;;
            *) _out="$_out $_u" ;;
            esac
            continue
            ;;
        esac
        echo "observe-units: $INSTALLER beyond-rows printed '$_u', not a unit name. REFUSING." >&2
        return 1
    done
    if [ -z "$_out" ]; then
        echo "observe-units: every roles.toml row was skipped or excluded, so the" >&2
        echo "    derived roster is empty. REFUSING; nothing to watch is a config fault." >&2
        return 1
    fi
    # Word-split on purpose: one unit per line is what every caller reads.
    # shellcheck disable=SC2086
    printf '%s\n' $_out
}

case "${1:-}" in
--roster)
    derive_roster || exit 78 # EX_CONFIG
    exit 0
    ;;
"") ;;
*)
    echo "usage: $(basename "$0") [--roster]" >&2
    exit 2
    ;;
esac

: "${HOST_ID:?HOST_ID is required and must match the estate node id}"
: "${JOBS_API:?JOBS_API is required}"

# THE ROLES, read the way the converge reads them (node-roles.sh: the
# registry, else the last declaration this host has evidence for, else
# [always] only — never every row on a dark read). node-roles.sh is
# bash; this observer is sh, so the read runs in a bash child and hands
# back the two values it exports. Its notes go to stderr, where the
# unit's journal keeps them. A preset BOSS_NODE_ROLES wins, as it does
# for the converge.
roles_source="preset"
if [ -z "${UNITS:-}" ] && [ -z "${BOSS_NODE_ROLES+set}" ]; then
    _read=$(BOSS_ESTATE_NODES_URL="${BOSS_ESTATE_NODES_URL:-$JOBS_API/api/estate/nodes}" \
        BOSS_CONVERGE_NAME=observe-units \
        bash -c '. "$1" && read_node_roles "$2" >&2 && printf "%s\n%s" "$BOSS_NODE_ROLES" "$BOSS_NODE_ROLES_SOURCE"' \
        _ "$(dirname "$0")/node-roles.sh" "$HOST_ID") || {
        echo "observe-units: the roles read ($(dirname "$0")/node-roles.sh) failed for $HOST_ID" >&2
        exit 78 # EX_CONFIG
    }
    BOSS_NODE_ROLES=$(printf '%s\n' "$_read" | sed -n 1p)
    roles_source=$(printf '%s\n' "$_read" | sed -n 2p)
    export BOSS_NODE_ROLES
fi

# NOT `$(derive_roster | tr ...)`: a pipeline's status is the LAST
# command's, so a refusal would be laundered into tr's 0 and the observer
# would carry on with an empty roster.
roster_derived=false
if [ -z "${UNITS:-}" ]; then
    _derived=$(derive_roster) || exit 78 # EX_CONFIG
    UNITS=$(printf '%s\n' "$_derived" | tr '\n' ' ')
    roster_derived=true
fi

# Word-split once; an observer with nothing to watch is a
# misconfiguration, not a vacuously healthy host.
# shellcheck disable=SC2086
set -- $UNITS
if [ $# -eq 0 ]; then
    echo "observe-units: UNITS is empty — nothing to watch is a config fault" >&2
    exit 78 # EX_CONFIG
fi

units_json='[]'
unhealthy=""

for unit in "$@"; do
    # `systemctl show` answers for ANY name (not-found included) and
    # omits properties a unit kind does not have (timers carry no Type
    # or ExecMainStatus), so every extraction tolerates absence.
    props=$(systemctl show "$unit" \
        --property=LoadState,ActiveState,SubState,Result,ExecMainStatus,Type)
    load=$(printf '%s\n' "$props" | sed -n 's/^LoadState=//p')
    active=$(printf '%s\n' "$props" | sed -n 's/^ActiveState=//p')
    sub=$(printf '%s\n' "$props" | sed -n 's/^SubState=//p')
    result=$(printf '%s\n' "$props" | sed -n 's/^Result=//p')
    exec_status=$(printf '%s\n' "$props" | sed -n 's/^ExecMainStatus=//p')
    svc_type=$(printf '%s\n' "$props" | sed -n 's/^Type=//p')

    healthy=true
    if [ "$load" != "loaded" ]; then healthy=false; fi
    if [ "$active" = "failed" ]; then healthy=false; fi
    case "$result" in "" | success) ;; *) healthy=false ;; esac
    # SYSTEMD'S RESULT IS THE VERDICT; ExecMainStatus IS ITS EVIDENCE
    # (backlog d08b7903). A `-`-prefixed ExecStart that exits nonzero
    # leaves ExecMainStatus at that exit while systemd records
    # Result=success — the line was declared tolerable — and so does an
    # exit SuccessExitStatus= names. Judging the status on its own
    # reported the forge's estate-observe-host.service red whenever its
    # dash-prefixed observe-volumes.sh line could not reach the jobs API,
    # on a run whose journal said "Deactivated successfully"; one run
    # stood in three comparisons and filed an urgent ESTATE ALARM
    # thirteen times. A non-success Result is already red above, so the
    # status decides only when systemd gave no Result at all: a missing
    # verdict is not read as a passing one.
    if [ -z "$result" ]; then
        case "$exec_status" in "" | 0) ;; *) healthy=false ;; esac
    fi
    # Expected-active, derived: oneshot services rest inactive between
    # firings; everything else watched here (daemons, armed timers)
    # must be active. `activating` is deliberately unhealthy — a
    # crash-looping conductor is not a running one, and one flapped
    # 5-minute reading clears on the next firing.
    expect_active=true
    case "$unit" in
    *.service) if [ "$svc_type" = "oneshot" ]; then expect_active=false; fi ;;
    esac
    if [ "$expect_active" = "true" ] && [ "$active" != "active" ]; then
        healthy=false
    fi

    journal=""
    if [ "$healthy" = "false" ]; then
        unhealthy="$unhealthy $unit"
        journal=$(journalctl -u "$unit" -n 20 --no-pager 2>&1 || true)
    fi

    units_json=$(printf '%s' "$units_json" | jq \
        --arg unit "$unit" --arg load "$load" --arg active "$active" \
        --arg sub "$sub" --arg result "$result" --arg exec "$exec_status" \
        --arg journal "$journal" --argjson healthy "$healthy" \
        '. + [{
            unit: $unit, load_state: $load, active_state: $active,
            sub_state: $sub, result: $result,
            exec_main_status: (if $exec == "" then null else ($exec | tonumber) end),
            healthy: $healthy
        } + (if $journal == "" then {} else { journal: $journal } end)]')
done

if [ -z "$unhealthy" ]; then node_healthy=true; else node_healthy=false; fi

# ---------------------------------------------------------------------
# WHAT RUNS HERE THAT NOBODY DECLARED (backlog 6647ac9a; page audit
# 2cff1d6e, GAP 14).
#
# The roster above is derived from what the host DECLARES, which is what
# stopped the 2026-09-15 false alarms — and it made the opposite class
# invisible by construction. The retired boss-ml-api.service, stopped by
# retire-second-stack on 2026-09-15, was running again on boss-gcp from
# 2026-09-20 (PID 1601343, ops-request 5acce6ec), and every five-minute
# reading said "15 units watched, all healthy": the estate record and
# /it/estate read the host clean while a retired service ran on it.
#
# So the host is also asked what it IS running under its installers' prefixes,
# and every unit outside the roster rides the node as `undeclared_units`
# — estate compare counts it as observed_not_declared, the paperwork
# class it already has for a machine nobody declared. Paperwork, not a
# sick unit: it does not turn the node unhealthy or fail this run
# (estate.alarm does not raise on observed_not_declared, and failing
# here would latch the observer red over a unit it does not watch).
# Running means active or activating: a crash-looping undeclared unit
# is still trying to run. The observer's own service is mid-run as this
# asks, so the exclusion list applies here too.
#
# A FAILED ENUMERATION IS RECORDED, never an empty list — an empty list
# reads "looked, found none", which is the clean reading this replaces.
# A hand run (UNITS=) watches a list nobody declared, so it makes no
# claim either way and neither key is written.
undeclared_json=""
undeclared_unread=""
undeclared=""
if [ "$roster_derived" = "true" ]; then
    # The watch list already comes from the installer's rows and source
    # files. Derive the scan families from that same list (feb676ae):
    # boss-gcp uses boss-*, while the forge also installs forge-*,
    # cluster-* and other families. A new installer family needs no
    # observer edit. Keep the original boss-* scope as a floor: a role
    # leaving the roster must not hide a retired BOSS unit still running
    # (review 81f9a9a9). A name without a hyphen contributes its exact name.
    # Disable pathname expansion while passing these patterns as data;
    # systemctl, and the matching case below, interpret the wildcards.
    set -f
    _scan_patterns=$(
        {
            printf '%s\n' 'boss-*'
            for _unit in $UNITS; do
                _stem=${_unit%.*}
                case "$_stem" in
                *-*) printf '%s-*\n' "${_stem%%-*}" ;;
                *) printf '%s\n' "$_unit" ;;
                esac
            done
        } | sort -u
    )
    _rc=0
    # Word-split the derived list; glob expansion stays disabled.
    # shellcheck disable=SC2086
    _listed=$(systemctl list-units --type=service,timer --state=active,activating \
        --no-legend --plain $_scan_patterns 2>&1) || _rc=$?
    if [ "$_rc" -ne 0 ]; then
        undeclared_unread="systemctl list-units exited $_rc: $(printf '%s' "$_listed" | tr '\n' ' ')"
        echo "observe-units: $undeclared_unread" >&2
    else
        undeclared_json='[]'
        while read -r _u _load _active _sub _rest; do
            case "$_u" in *.service | *.timer) ;; *) continue ;; esac
            _managed=false
            for _pattern in $_scan_patterns; do
                case "$_u" in $_pattern) _managed=true; break ;; esac
            done
            [ "$_managed" = "true" ] || continue
            case " $UNITS $ROSTER_EXCLUDE " in *" $_u "*) continue ;; esac
            undeclared="$undeclared $_u"
            undeclared_json=$(printf '%s' "$undeclared_json" | jq \
                --arg unit "$_u" --arg active "$_active" --arg sub "$_sub" \
                '. + [{ unit: $unit, active_state: $active, sub_state: $sub }]')
        done <<EOF
$_listed
EOF
    fi
    set +f
fi

# One node — this host — carrying its units. The estate door refuses
# an observation with no nodes (a probe that saw nothing is a failed
# probe), and every estate consumer finds the host id where the other
# scopes put it.
# The roles the roster was derived under, and which source answered
# them, ride the observation: a reading of 3 units under `none` and a
# reading of 13 under `registry` are different questions, and the
# record says which was asked.
observation=$(jq -n \
    --arg id "$HOST_ID" \
    --arg observer "boss-estate-observe-units" \
    --arg roles "${BOSS_NODE_ROLES:-}" \
    --arg roles_source "$roles_source" \
    --argjson healthy "$node_healthy" \
    --argjson units "$units_json" \
    --arg undeclared "$undeclared_json" \
    --arg undeclared_unread "$undeclared_unread" \
    '{
      observed_at: (now | todate),
      observer: $observer,
      scope: "host-units",
      nodes: [{ id: $id, healthy: $healthy, units: $units,
                roles: $roles, roles_source: $roles_source }
              + (if $undeclared == "" then {} else { undeclared_units: ($undeclared | fromjson) } end)
              + (if $undeclared_unread == "" then {} else { undeclared_unread: $undeclared_unread } end)]
    }')

echo "observing $HOST_ID units: $# watched (roles: ${BOSS_NODE_ROLES:-none}, $roles_source), undeclared:${undeclared:- none}, unhealthy:${unhealthy:- none}"

# No temp file, body and status in one capture — the same lesson
# observe-host.sh carries (its first scheduled firing turned a curl -o
# write error into an UNREACHABLE lie).
#
# observe-lib.sh, beside this script as it is beside observe-host.sh,
# carries two things this post shares with post_observation and must not
# spell again (backlog f85ebd8a, N-c of review 7c5ecf57; CLAUDE.md §9a):
# the one shell token reader, which it sources only when that is there,
# and the time bound's rule, observe_post_bound. This post keeps its own
# curl: it signs as the unit observer, fails the unit rather than
# spooling, and says so on stderr.
. "$(dirname "$0")/observe-lib.sh"

# The machine token is presented, never required (design 6805c764;
# backlog 2710c8fc): the reader is called here in the script's own shell
# before the `$(…)`. Anything short of a header — no lib, no slot, a
# refused slot, a host off the estate's list, a file that cannot be made
# — posts unstamped, as before.
MT_HDR=""
if command -v machine_token_header >/dev/null 2>&1; then
    machine_token_header MT_HDR "$JOBS_API" || MT_HDR=""
fi
# A TIME BOUND (backlog df38075a, the half of F1 the first car left):
# observe_post_bound's, in observe-lib.sh. Curl exit 28 fails the unit
# like any other unreachable API.
observe_post_bound
resp=$(printf '%s' "$observation" | curl -q -s -w '\n%{http_code}' \
    --connect-timeout 10 --max-time "$OBSERVE_POST_MAX_TIME" \
    -X POST -H 'content-type: application/json' \
    ${MT_HDR:+-H "$MT_HDR"} \
    -H 'x-boss-user: {"id":"automation:estate-observer-units","role":"platform-admin","access_tier":"operator"}' \
    --data-binary @- \
    "$JOBS_API/api/estate/observation") ||
    { rc=$?; echo "jobs api: curl failed (exit $rc, target $JOBS_API)" >&2; exit 1; }
code=${resp##*
}
body=${resp%
*}

echo "jobs api: $code $body"
if [ "$code" != "202" ]; then
    echo "jobs api: refused the observation ($code, target $JOBS_API)" >&2
    exit 1
fi

# The observation is recorded; NOW fail, so the alarm has a local half
# that survives losing the API: stderr names the units, systemd shows
# a failed observer, and the maintenance packet stays open on the SoR
# until a healthy run closes it.
if [ -n "$unhealthy" ]; then
    echo "unhealthy:$unhealthy — observation recorded; failing loud locally too" >&2
    exit 1
fi
