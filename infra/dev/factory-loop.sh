#!/usr/bin/env bash
# factory-loop.sh — the factory's builder CLI, supervised (backlog
# 628dc540, David's request 2026-10-28).
#
# THE CASE. On 2026-10-28 agent-codex, the factory, stopped on a
# temporary model-capacity limit at about 06:42Z and nothing restarted it
# until David did at about 19:20Z — the factory down about 12.5 h — and
# again from about 20:57Z to 22:38Z. It ran as the interactive TUI in the
# `codex` tmux session (dev-session.sh option 2), and on a capacity error
# that TUI waits at an error prompt and never exits, so even a
# restart-on-exit loop around it would never fire.
#
# WHAT THIS DOES INSTEAD. It runs the CLI's NON-INTERACTIVE mode one turn
# at a time, forever:
#   - each turn is `codex exec`, driven by the factory prompt
#     (infra/dev/factory-drain.md), and after the first turn it RESUMES
#     the same codex session (`codex exec resume <id> -`), so the factory
#     keeps its context across turns and across restarts. The id is read
#     off the turn's HEADER only — the line `session id: <uuid>` in its
#     first lines, as codex-cli 0.159.3 prints it (measured offline
#     2026-10-29) — never a uuid the turn's own work printed later (a
#     work-session id read as the codex session; review 97bb7698
#     finding 5). It may be pinned with FACTORY_CODEX_SESSION. A resume
#     id is dropped after two resumed turns in a row fail ON THE ID
#     ITSELF: measured, a resume of an id codex has no rollout for
#     prints one `Error: thread/resume: ... no rollout found ...` line
#     and exits 1 at once, every time, so a bad id kept would cost the
#     30-minute rung forever. A limit or any other failure never counts
#     toward the drop (review 1c7ab966 N3): in a capacity outage, the
#     case this file exists for, the old any-failure count dropped the
#     session on the second limited turn, about 7 minutes in, and the
#     factory came back cold. No id means a fresh turn, which is
#     correct, only colder;
#   - every turn runs with approval_policy "never" (finding 8). Measured
#     offline 2026-10-29 with a dead local provider and a scratch
#     CODEX_HOME holding infra/dev/cli/codex-config.toml: under that
#     config's "on-request", `codex exec` 0.159.3 printed
#     `approval: never` in its header — exec answers no approval prompt.
#     The loop states it rather than inherit an exec default a later CLI
#     may change, because a turn waiting on an approval nobody is there
#     to give is the stall this file exists to end;
#   - a turn that exits non-zero, or whose CLI says it hit a rate or
#     capacity limit, is a FAILED turn: the loop writes a restart note on
#     the factory's open work-session and waits 2, 5, 10, 20 minutes,
#     then 30 minutes every time after, and never gives up. A clean turn
#     resets the ladder. A reset the CLI reports is recorded and can
#     bring the next try FORWARD, never push it past the ladder's step:
#     a limit can be reset early, and David reset Claude B's weekly limit
#     at about 15:00Z on 2026-12-04, 63 h before the Dec 7 06:00Z its
#     CLI printed (backlog 2d79f0f3). The limit words are read only on a
#     non-zero exit
#     (the turn's last lines) or on the CLI's OWN error line (`ERROR: `
#     or `Error: `, as codex prints one): a clean turn whose final
#     message relays a restart note's reason is not a limit (finding 4);
#   - at every turn START and at a CLEAN turn's END the loop stamps
#     `last_active_at` on the
#     factory's open work-session beside a `factory_turn` key (decided
#     2026-10-29 on 628dc540): work-session-ends-when-silent ends a
#     session six hours after its last `last_active_at`, and codex has no
#     prompt hook to write one, so without this a healthy factory's
#     session closed about 6 h after it opened. The `factory_turn` key
#     marks the write as the supervisor's, which the silent-session rule
#     ignores, so a loop relaunching a limited CLI never reads as the
#     factory speaking. A FAILED turn's end beat stamps no
#     `last_active_at`: it writes `factory_turn` alone, with the turn's
#     outcome, its restart reason and the reset the CLI reported, so the
#     record says what the turn came to (backlog 2d79f0f3). That alone
#     does not stop `boss orient` reading a seat out of its weekly limit
#     as "last prompt 24m ago", as it did from 08:35Z on 2026-12-04: the
#     START beat still stamps `last_active_at` on every retry, a limited
#     turn ends seconds later, and orient reads that stamp. Rendering
#     `factory_turn.outcome` there is orient's follow-up, not this loop's;
#   - every turn's output is tee'd into this pane and appended to the log
#     (FACTORY_LOG), so David can still watch it live and read it after.
#     The log is rotated whenever it passes 10 MB — at a turn's start and
#     AS a turn writes it (review 1c7ab966 N5: one 4 h turn could grow it
#     past the bound) — keeping five files, the log and .1 to .4
#     (finding 6: it grew on the /work PVC without bound).
#
# THE RESTART NOTE IS VISIBILITY, NOT A DEPENDENCY. It goes through the
# pod's boss-api door onto the newest open work-session whose `actor` is
# FACTORY_SESSION_ACTOR (agent-codex), under a NEW key per restart,
# `factory_restart_<YYYYMMDDTHHMMSSZ>`: the reason, the exit code, the
# wait and the log. When the API is dark the note is skipped with a line
# in the log and the loop goes on — a supervisor that needs the system it
# reports to is not a supervisor (CLAUDE.md, "an arm that needs the
# patient is not an arm"). The `factory_restart_` prefix is the one the
# rule a-silent-factory-holding-claimed-work-is-alarmed ignores, so these
# notes never read as the factory speaking; the handler's test holds the
# two equal.
#
# THE INTERACTIVE PATH STAYS. dev-session.sh keeps option 2 (`codex`, the
# TUI) and adds this as option 6 (`codex-factory`); the two refuse to
# start beside each other, because two CLIs signing as one agent would
# race each other for the same queue.
#
# EVERY SEAT, NOT ONLY CODEX (backlog b513514c, 2026-11-17). On
# 2026-11-17 the factory stood idle 07:10Z-14:45Z (item 5627a4e1): this
# loop supervised Codex alone, while the conductor's interactive session
# ended its last background watch and Claude B sat at its prompt, and
# nothing woke either. So the loop now takes a SEAT, `factory-loop.sh
# <seat>`, a published row naming its CLI, the actor its
# work-session carries, its prompt and its pause. With no seat it is the
# file's first row, codex-factory, read off the row like any other, so
# option 6's command and agent-pane.sh's proof of it are unchanged.
# A `claude` seat runs Claude Code's non-interactive mode the same way:
# `claude -p --permission-mode auto`, the first turn under a session id
# the loop chooses (`--session-id`), every later turn `--resume` of it.
# Measured on Claude Code 2.1.326, 2026-11-17, against a scratch config
# home: an unknown resume id prints `No conversation found with session
# ID: <id>` and exits 1, and a home with no login prints `Not logged in ·
# Please run /login` and exits 1; both read as the CLI's own error line
# here, and only the first counts toward dropping the id.
#
# A CLAUDE SEAT OWNS ITS WORK-SESSION (review ce8970ce B1, 2026-11-17).
# Claude Code -p fires SessionStart AND SessionEnd (reason "other") on
# EVERY turn — measured on 2.1.326 by that review, with hooks that only
# copied their payloads — and the project's session-end hook completed
# the work-session's terminal `active` step at each one, so every turn
# filed and closed its own packet and no heartbeat here ever found one
# open. So the loop marks its turns BOSS_SEAT=<seat>, which
# session-end.sh honours by leaving the packet open, and runs the
# packet's life through the same two hooks, by hand: before a turn it
# FILES the conversation's packet when it has none open
# (session-start.sh, `source` seat), and it ENDS it (session-end.sh,
# unmarked) when the conversation ends — a dropped resume id, the turn
# bound, a signal. The packet is the one the hooks remember under the
# conversation id the loop chose, in the hooks' state directory, which
# the loop exports as BOSS_HOOK_STATE so it and every hook its turns
# fire read one place. Never another session of the same actor: tmux
# `dev`, the Remote Control door, signs as the conductor too.
#
# A PULL SEAT TAKES ITS WORK FROM ITS STATION (backlog 35f828cf, David's
# morning plan item 2, 2026-11-17). Every turn above runs a standing
# prompt that tells the executor to look for work, so a seat whose
# executor waits for a nomination or a tmux nudge does nothing until it
# gets one, and when the coordinator sleeps the factory sleeps. A seat
# whose row says `next` in its `pull` column has the loop do the looking,
# as machinery: before a turn it judges its ONE slot (a seat runs one
# CLI process, so it holds one step at a time) off the record, and
#   - a slot is HELD while any open agent-run of the seat's own agent has
#     its `building` step pending, ready or active — the agent read off
#     the agents registry, every name it goes by, and a run counted as
#     its own when its building is placed on one of them or the run is
#     signed by one (`metadata.agent`). The turn receives the seat's
#     prompt with the run IDs from that judgment, so the executor can
#     finish what it holds before claiming anything;
#   - a FREE slot (no such run) pulls with `boss dispatch --next --wait`,
#     the native station pull, which takes the first admissible step at the
#     seats the actor's agents row declares, in their order, and claims
#     it and opens its run as the seat's actor. Its stdout is the brief
#     and nothing else, so the turn is the seat's prompt with that brief
#     appended; the run it opened is read back off the record, and holds
#     the slot until its building ends;
#   - an empty answer is no admissible work: no turn, no model call, the
#     seat's pause, then another pull; so is exit 75, no room for the
#     run the pull opened — its pool full, or the host's last slot kept
#     for another profile (backlog e88ca65c) — which the pull ended and
#     whose step it handed back (design 3425caf6 D4): nothing is held, so
#     it is no note and no rung of the ladder;
#   - a non-zero pull is the door's refusal, kept whole in the log and
#     written as a restart note, on the same ladder as a failed turn.
#     The next pull is the same door again (the native pull journal
#     replays or ends a request whose answer was lost); the loop never
#     falls back to the standing prompt to find work some other way;
#   - a slot the record cannot judge (the registry or the run listing
#     cannot be read, is refused, or is cut short of its total; or no
#     agent row names the actor) pulls nothing and runs nothing until it
#     can: a second claim on a guess is the double claim this column must
#     never make. Each such pass is a restart note on the failure ladder,
#     so a seat that cannot judge looks troubled, not idle.
# AN EMPTY LISTING IS NOT A FREE SLOT (review f8cbaa0e B3, 2026-11-20).
# The listing door answers a denied read scope with 200 and nothing in
# it (boss-jobs http/jobs.rs list_jobs, "Denied -> return an empty
# collection"), and so does a wrong or dark instance; judged free, that
# blind read pulled on every pass. So, before a pull:
#   - the loop names the identity the pull signs as exactly as `boss`
#     does (identity.rs: BOSS_ACTOR, else $BOSS_ACTOR_FILE or
#     $HOME/.config/boss/actor, trimmed, blank naming nobody), hands it
#     to the pull, and pulls nothing when nothing names one or when it
#     is not a name of the seat's own agent row (the run would be
#     another agent's — a loop started by hand signs as the actor file);
#   - an empty listing is trusted only beside a control on the same
#     door: the newest run of ANY status that identity signed must be
#     listed. An agent the record shows no run of cannot tell an empty
#     answer from a blind one, so its first run is a hand's dispatch;
#   - a pull whose run is not read back HOLDS the seat: nothing more is
#     pulled, on the failure ladder, until the record lists a run of the
#     seat's agent building, or a run that identity signed newer than the
#     one the pull was judged against. That belief is kept beside the
#     log ($log.unseen) so a restart keeps it too; it can only refuse a
#     pull, never permit one, and a file there the loop cannot read or
#     remove, or one that holds anything but a run id, holds the seat
#     until a run of its agent is seen building (review 2d18db68 N11).
# THE HOLD ASSUMES EVERY RUN IS EQUALLY VISIBLE (review 2d18db68 N12).
# Either way the unseen hold releases — a run of the agent seen
# building, a newer run its signer signed — can be met by a run other
# than the one it waits for if the two reads see different runs: another
# process signing under the same login, a listing blind where the
# control sees, a partial read scope. Not reachable on 2026-11-21: one
# primary answers both reads and every agent-run is owned by the same
# person, so whoever can read one run reads them all. A seat whose actor
# reads through a narrower role than that must not be turned to `next`
# until the hold names the run it waits for, not a run like it.
# THE SLOT IS THE RECORD, NOT A FILE (review 0d65ef4c B1, 2026-11-20).
# The first build kept the pulled run's id in a file beside the log and
# parsed it out of the brief's prose; a failed write, a brief that
# worded its run line otherwise, or a restart under another log or after
# a kill each lost it, and the next pass pulled a second step while the
# first run still built. Nothing the loop keeps is a guard now, so a
# restarted loop, or a second loop on the seat that starts after the
# first pulled, reads the same answer. The loop's own writes stay the
# supervisor's: the heartbeat's `factory_turn` names the pass's `pull`
# outcome and run; the executor's writes are its own.
# Every row is `-` until a reviewed car turns one on: this changes who
# claims work unattended (trust boundary, mutating-verb).
#
# A factory standing turn receives the same held-run judgment
# (8edfe21c). A run that has handed its work to a gate can stay open
# after its building step ends. Keep the judgment separate from host
# capacity and the gate feed, and leave the standing turn able to read
# orders and report a stale or unavailable judgment.
#
# THE CONVERSATION IS ON THE RECORD (backlog 774cc869, car 1). From
# 2026-11-22 to 2026-11-26 Codex's seat resumed ONE conversation for
# 1257 turns. Over 2026-11-25 it stopped acting on its rewritten
# AGENTS.md (21:10Z) and on a replaced `order` key (01:29Z) while three
# builder slots stood free; restarted fresh at 02:02:13Z, it dispatched
# two reviews within a minute. Nothing on the record said how old that
# conversation was or what it had loaded, and the first run on the item
# (19b3f5a1) rightly refused to renew on a turn counter that restarts
# with this process and counts pull-only passes. So every CLI turn's
# beats carry `factory_turn.conversation`, the loop's account of the
# conversation the turn runs in:
#   - `id` (null for a fresh codex turn until its header names one),
#     `origin` — `fresh` when this loop began it, `pinned` when it
#     resumed an id it did not start (FACTORY_CODEX_SESSION), whose
#     `since` and `turns` then count from the adoption and are lower
#     bounds — `since`, and `turns`, the CLI turns run in it (a pass
#     that runs none is not one);
#   - `instructions`: the sha256 of each file the seat's CLI loads its
#     standing instructions from when a conversation begins (codex:
#     $CODEX_HOME/AGENTS.md and ./AGENTS.md; claude: $CLAUDE_CONFIG_DIR/
#     CLAUDE.md and ./CLAUDE.md; or FACTORY_INSTRUCTIONS), their digest
#     now, and the digest when the conversation began;
#   - `orders`: the digest of the work-session's order keys (`order`,
#     `david_order_*`, `conductor_order_add_*`, `coordinator_order_add_*`),
#     and the conversation turn it was first read on; null when the
#     read did not answer for the packet, never the digest of an empty
#     answer;
#   - `bounds` and `due`: the item's declared bounds (300 turns, 48 h)
#     and each reason the item names that holds — `instructions-changed`,
#     `turns-over-bound`, `age-over-bound`. An unacknowledged order is
#     not judged here: it also needs the seat's acknowledgement, which
#     this car does not read.
# A due conversation is SAID (the loop log) and RECORDED, never acted
# on: renewing one ends a live seat's context, and doing that
# unattended waits on its own reviewed car and decision.
#
# The seams, unset on the pod: FACTORY_CLI (the CLI to run), FACTORY_SLEEP
# (what waits), FACTORY_MAX_TURNS (stop after n passes, each a turn but
# a pull seat's pass that runs none; 0 is forever),
# FACTORY_TURN_PAUSE (seconds between clean turns), FACTORY_TURN_TIMEOUT
# (seconds before a turn that never returns is killed and counted as
# failed), FACTORY_PROMPT_FILE, FACTORY_LOG, FACTORY_LOG_MAX_BYTES and
# FACTORY_LOG_KEEP, FACTORY_SEATS (the seat list), FACTORY_PROFILES (the
# accounts' credits profiles, acbbf67f), and the conversation record's
# FACTORY_INSTRUCTIONS (the instruction files, space-separated),
# FACTORY_RENEW_TURNS and FACTORY_RENEW_HOURS (its declared bounds).

set -u

here=${0%/*}
# This file's own age (backlog 0b36dd65): it runs from the main checkout.
# Warn and proceed — a factory stopped by a door is the defect this file
# exists to end.
if [ -r "$here/door-freshness.sh" ]; then
  # shellcheck source=door-freshness.sh
  . "$here/door-freshness.sh"
  if stale=$(door_is_stale "$0"); then
    echo "factory-loop: WARNING - $stale" >&2
  fi
fi

# shellcheck source=factory-seat-alarm.sh
. "$here/factory-seat-alarm.sh"
# shellcheck source=../lib/jq.sh
. "$here/../lib/jq.sh"

# The admitted seat binds to one published revision at startup. A bare
# start uses its first row and keeps option 6's existing log name.
seat=${1:-}
# The unbound pod template is inert even when the registry is unreadable.
# The tree-wide seat pod pin executes the template's argument against this.
if [ "$seat" = no-seat-chosen ]; then
  echo 'factory-loop: REFUSED: no seat was bound to the pod template - nothing is run' >&2
  exit 64
fi
sleep_cmd=${FACTORY_SLEEP:-sleep}
if [ -n "${FACTORY_SEATS:-}" ]; then
  seat_source=$FACTORY_SEATS
  seat_rows=$(<"$FACTORY_SEATS") || exit 64
else
  seat_source='the published factory seats'
  while :; do
    if seat_rows=$(timeout 15 boss factory seats) && [ -n "$seat_rows" ]; then
      break
    else
      seat_read_status=$?
    fi
    case $seat_read_status in
      3) echo 'factory-loop: waiting for factory seats: no published revision' >&2 ;;
      *) echo 'factory-loop: waiting for factory seats: read failed' >&2 ;;
    esac
    "$sleep_cmd" 60 || exit 1
  done
fi
row=$(awk -v s="$seat" '$1 !~ /^#/ && NF > 0 && (s == "" || $1 == s) { print $1, $2, $3, $4, $5, $7; exit }' <<<"$seat_rows")
if [ -z "$row" ]; then
  echo "factory-loop: REFUSED: no seat '${seat:-(the first row)}' in $seat_source - nothing is run" >&2
  exit 64
fi
read -r seat_name kind seat_actor seat_prompt seat_pause seat_pull <<<"$row"
log=${FACTORY_LOG:-$HOME/.local/state/boss/factory-loop${seat:+-$seat}.log}
mkdir -p "${log%/*}"
say() { printf 'factory-loop %s: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" | tee -a "$log"; }

if [ -z "${FACTORY_SEATS:-}" ]; then
  seat_revision=${seat_rows%%$'\n'*}
  if [ -n "${BOSS_FACTORY_LAUNCH:-}" ] && [ "$BOSS_FACTORY_LAUNCH" != "$seat_name|$seat_revision" ]; then
    say "REFUSED: the published revision or selected seat changed after the launch check - nothing is run" >&2
    exit 64
  fi
  if [ -n "${BOSS_ACTOR:-}" ] && [ "$seat_actor" != "$BOSS_ACTOR" ]; then
    say "REFUSED: published seat '$seat_name' differs from the launching session's actor - nothing is run" >&2
    exit 64
  fi
fi
seat_prompt=$here/../../$seat_prompt
# The pull column (35f828cf): `-` runs the standing prompt every turn,
# `next` pulls through the station door (see the header). Anything else
# is refused rather than guessed at.
case ${seat_pull:--} in
  - | next) seat_pull=${seat_pull:--} ;;
  *)
    echo "factory-loop: REFUSED: seat '$seat_name' names pull '$seat_pull'; a seat pulls with 'next' or not at all ('-')" >&2
    exit 64
    ;;
esac
case $kind in
  codex | claude) ;;
  *)
    echo "factory-loop: REFUSED: seat '$seat_name' names CLI '$kind'; a turn is defined only for codex and claude" >&2
    exit 64
    ;;
esac

# Published rows carry seven columns and declare login by default.
# Only the billing fixture has an eighth column that can change between
# turns. Its row must still belong to the actor bound at startup.
declared_claude_billing() {
  if [ -z "${FACTORY_SEATS:-}" ]; then
    echo login
    return
  fi
  awk -v seat="$seat_name" -v actor="$seat_actor" '
    { sub(/[[:space:]]*#.*/, "") }
    $1 == seat {
      matches++
      if ($2 == "claude" && $3 == actor && NF <= 8) {
        if (NF < 8 || $8 == "login") mode = "login"
        if ($8 == "credits") mode = "credits"
      }
    }
    END {
      if (matches != 1 || mode == "") exit 1
      print mode
    }
  ' "$FACTORY_SEATS" 2>/dev/null
}

cli=${FACTORY_CLI:-$kind}
prompt_file=${FACTORY_PROMPT_FILE:-$seat_prompt}
actor=${FACTORY_SESSION_ACTOR:-$seat_actor}
pause=${FACTORY_TURN_PAUSE:-$seat_pause}
# The kill bound is a BACKSTOP for a turn that never returns, never a
# budget (backlog ba40cad5): factory-drain.md rules 6-7 never wait on a
# gate, end a wait-only turn after ~20 minutes, and wait on a builder
# only until its report (the build, then ~12 minutes past its gate
# launch), so an obeying turn is done long before it. 14400 s (4 h) killed claude-b-factory turn 111 on
# 2026-11-22 after four hours of waiting on gates, and both builder
# subagents it held. 7200 s: in the five seat logs to that day, codex's
# longest turn was 2321 s and claude-b's p95 7172 s, the latter with its
# gate waits still inside.
turn_timeout=${FACTORY_TURN_TIMEOUT:-7200}
max_turns=${FACTORY_MAX_TURNS:-0}
session=${FACTORY_CODEX_SESSION:-}
log_max=${FACTORY_LOG_MAX_BYTES:-10485760}
log_keep=${FACTORY_LOG_KEEP:-5}

# A bound must fit both the calculation and the number written to the
# conversation record (774cc869). Check decimal length before Bash
# evaluates the value: oversized digits can wrap to zero or negative.
renewal_bound() {
  local name=$1 value=$2 fallback=$3 maximum=$4
  if [[ $value =~ ^[0-9]+$ ]]; then
    value=${value#"${value%%[!0]*}"}
    value=${value:-0}
    # Both maxima have 16 digits, so a value of this length fits in
    # signed 64-bit arithmetic before we compare it with the maximum.
    if [[ ${#value} -le ${#maximum} ]] && (( 10#$value <= maximum )); then
      printf '%s\n' "$value"
      return 0
    fi
  fi
  printf 'factory-loop: WARNING - %s must be a whole number from 0 to %s; using %s\n' "$name" "$maximum" "$fallback" >&2
  printf '%s\n' "$fallback"
}

# Turns use the JSON safe-integer range. Hours must also fit in Bash
# after multiplication by 3600.
renew_turns=$(renewal_bound FACTORY_RENEW_TURNS "${FACTORY_RENEW_TURNS:-300}" 300 9007199254740991)
renew_hours=$(renewal_bound FACTORY_RENEW_HOURS "${FACTORY_RENEW_HOURS:-48}" 48 2562047788015215)

# A claude seat's turns are marked as the seat's, and the hooks' state
# root is the loop's (see the header): lib.sh reads BOSS_HOOK_STATE
# first, so exporting the value it would default to makes the hooks
# and this loop read one directory by construction.
hooks=$here/hooks
if [ "$kind" = claude ]; then
  export BOSS_SEAT=$seat_name
  export BOSS_HOOK_STATE=${BOSS_HOOK_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/boss/sessions}
fi

# The approval every turn runs under (see the header): exec has nobody
# to ask.
policy='approval_policy="never"'

# The waits after a failed turn, in seconds: 2, 5, 10, 20, then 30
# minutes for every failure after (628dc540's decision).
backoff=(120 300 600 1200 1800)

# The loop's own version-one recognition. It reads a turn whenever the
# reader returns no decision: while the reader command is absent (a
# pre-reader binary during a rollout), and when the reader fails or
# prints something that is not a decision, so a broken reader is never
# worse than an absent one (review 250b8289 B1, 2026-12-02). The reader
# falls back to the same compiled baseline itself on a jobs outage or a
# refused read. These words, err_re below and reported_limit_reset's
# clauses are copies of boss_jobs::operating_rules, held equal by
# boss-testing's the_factory_loop_reads_limits_with_the_compiled_words,
# which names the entry that drifts: change both (backlog dc14d9a8).
limit_re='rate[ _-]?limit|usage[ _-]?limit|capacity[ _-]?(limit|unavailable)|at capacity|model capacity|overloaded|too many requests|quota exceeded|currently experiencing high load|\b(weekly|daily|session)[ _-]limit\b|\bhit your ([[:alpha:]]+[[:blank:]]+){0,4}limit\b'

# A resume that failed on the ID, read only off the CLI's own error line:
# "no rollout found for thread id" is codex-cli 0.159.3's measured words
# for an unknown id (2026-10-29, offline); the rest name an id the CLI
# no longer has (not found, unknown, expired).
resume_re='no rollout found|thread/resume failed|(thread|session|conversation)( id)? (not found|is unknown|has expired|expired)|unknown (thread|session|conversation)|no conversation found'

# The CLI's OWN error line, which a clean turn's work never starts with:
# codex prints `ERROR: ` or `Error: `; Claude Code -p prints `API Error: `
# for a refused model call and, measured on 2.1.326, the bare `No
# conversation found with session ID:` and `Not logged in` lines. A
# Claude limit is `Claude AI usage limit reached` or an API error
# naming rate_limit or overloaded, which limit_re reads with the words
# below.
case $kind in
  codex) err_re='^(ERROR|Error): ' ;;
  claude)
    err_re='^(API Error|Error|ERROR): |^No conversation found|^Not logged in'
    limit_re="$limit_re|limit reached"
    ;;
esac

turn_out=$log.turn
note_body=$log.note.json
beat_body=$log.beat.json
pulled=$log.pulled
pull_err=$log.pull.err
turn_prompt=$log.prompt
unseen_file=$log.unseen
limit_err=$log.limit.err
usage_err=$log.usage.err
limit_cache=null

[ -z "${seat_revision:-}" ] || say "seat $seat_name admitted from $seat_revision"

# The same supervisor keeps the last validated live row between turns.
# A refused read clears that cache, and the reader still classifies the
# turn with its compiled default. Anything that is not a decision falls
# through to limit_re below (review 250b8289 B1, 2026-12-02).
classify_limit_turn() {
  local decision rc=127
  credit_exhausted=false
  limit_rule='seat-limit-wordings v1 (compiled, reader command absent)'
  if command -v boss >/dev/null 2>&1; then
    decision=$(boss rule classify-seat-limit "$kind" "$code" "$turn_out" 2>"$limit_err" <<<"$limit_cache")
    rc=$?
    if [ "$rc" -eq 0 ] && jq_doc_text "$decision" && jq -es '
      length == 1 and (.[0] |
        (.rule | type == "string" and length > 0 and length <= 256)
        and (.limit | type == "boolean")
        and (.reset_hints | type == "array" and length <= 20 and all(.[]; type == "string" and length <= 4096))
        and (.cache == null or (.cache | type == "object")))
    ' >/dev/null 2>&1 <<<"$decision"; then
      limit_rule=$(jq -r '.rule' <<<"$decision")
      limit_cache=$(jq -c '.cache' <<<"$decision")
      credit_exhausted=$(jq -r '.credit_balance_exhausted == true' <<<"$decision")
      if [ "$(jq -r '.limit' <<<"$decision")" = true ]; then
        reason='model rate or capacity limit'
        limit_lines=$(jq -r '.reset_hints[]' <<<"$decision")
      fi
      return
    fi
    if [ "$rc" -ne 2 ] || ! grep -Fq -e "error: unrecognized subcommand 'classify-seat-limit'" \
      -e "error: unrecognized subcommand 'rule'" "$limit_err"; then
      limit_rule="seat-limit-wordings v1 (compiled, reader did not return a decision, exit $rc)"
    fi
  fi
  limit_cache=null
  if limit_lines=$(grep -Ei "$limit_re" <<<"$cli_errors") ||
    { [ "$code" -ne 0 ] && limit_lines=$(grep -Ei "$limit_re" <<<"$(tail -n 20 "$turn_out")"); }; then
    reason='model rate or capacity limit'
  fi
}

# Five files of 10 MB: the log, then .1 (newest) to .4 (oldest).
rotate_log() {
  local size i
  size=$(stat -c %s "$log" 2>/dev/null || echo 0)
  [ "$size" -ge "$log_max" ] || return 0
  i=$((log_keep - 1))
  rm -f "$log.$i"
  while [ "$i" -gt 1 ]; do
    [ -e "$log.$((i - 1))" ] && mv -f "$log.$((i - 1))" "$log.$i"
    i=$((i - 1))
  done
  mv -f "$log" "$log.1"
}

# Echo a turn's output to this pane and append it to the log, rotating
# whenever the log passes its bound mid-turn. The size is counted as
# lines are written (one stat at the start and after each rotation, never
# a fork per line). Each line is opened for append on its own, so a
# rotation's mv never leaves a writer on the old file.
log_turn() {
  local line size
  size=$(stat -c %s "$log" 2>/dev/null || echo 0)
  while IFS= read -r line || [ -n "$line" ]; do
    printf '%s\n' "$line"
    printf '%s\n' "$line" >>"$log"
    size=$((size + ${#line} + 1))
    if [ "$size" -ge "$log_max" ]; then
      rotate_log
      size=$(stat -c %s "$log" 2>/dev/null || echo 0)
    fi
  done
}

if [ ! -s "$prompt_file" ]; then
  say "REFUSED: the factory prompt $prompt_file is missing or empty - no turn can be driven"
  exit 66
fi

# The seat's open work-session. Codex's: the newest open one its actor
# carries. A claude seat's: the one the hooks remember for the
# conversation the loop chose, which own_session has checked open
# before the turn — never another session of the same actor (the `dev`
# door). Before that conversation has a packet there is none.
open_session() {
  local q body
  if [ "$kind" = claude ]; then
    [ -n "$session" ] || return 1
    tr -d '[:space:]' <"$BOSS_HOOK_STATE/$session/packet" 2>/dev/null
    return 0
  fi
  q=$(jq -rn --arg a "$actor" '{actor: $a} | tojson | @uri')
  body=$(boss-api GET "/api/jobs?kind=work-session&status=open&order=newest&full=false&limit=5&metadata=$q" 2>/dev/null) || return 1
  jq -r '.data[0].id // empty' <<<"$body"
}

# A claude seat's packet, OPEN before its turn (B1; see the header). The
# packet the hooks remember is judged off its own `active` step; one
# that has ended (the six-hour silent-session clock after a dark API,
# or a hand) is forgotten, and a conversation with none is given one
# through session-start.sh exactly as Claude Code would fire it. An
# answer that cannot be read judges nothing: the packet is kept, and a
# conversation the hook could not file for is filed on a later turn —
# Claude Code's own SessionStart files it meanwhile when it can.
own_session() {
  local dir=$BOSS_HOOK_STATE/$session packet job state
  packet=$(tr -d '[:space:]' <"$dir/packet" 2>/dev/null)
  if [ -n "$packet" ]; then
    job=$(boss-api GET "/api/jobs/$packet" 2>/dev/null) || return 0
    state=$(jq -r 'if (.steps | type) == "array" and (.steps | length) > 0
      then (if any(.steps[]; .spec_slug == "active" and (.status == "ready" or .status == "active"))
        then "open" else "ended" end)
      else "unknown" end' <<<"$job" 2>/dev/null)
    [ "$state" = ended ] || return 0
    say "work-session $packet of seat $seat_name has ended - the seat files a new one for conversation $session"
    rm -f "$dir/packet"
  fi
  jq -nc --arg s "$session" --arg cwd "$PWD" \
    '{session_id: $s, source: "seat", cwd: $cwd, hook_event_name: "SessionStart"}' |
    "$hooks/session-start.sh" >>"$log" 2>&1
  packet=$(tr -d '[:space:]' <"$dir/packet" 2>/dev/null)
  if [ -n "$packet" ]; then
    say "work-session $packet is seat $seat_name's, for conversation $session"
  else
    say "work-session NOT filed for seat $seat_name: the session-start hook's line above says why"
  fi
}

# What a claude turn is billed to (backlog acbbf67f; design cb5cc751 Q1;
# David 2026-12-25, decision 2afcab3c: a turn uses only its own account,
# says which one paid, and spends credits only under the payer rule,
# subscription first). Read before every pass. The DECLARATION is never a
# reason to run no turn: a `credits` or unreadable one used to pause the
# seat, and claude-b lost 6.5 hours on 2026-12-18 while its subscription
# had room. A sign-in source ahead of the login is one (ahead_of_login).
#
# THE LOGIN IS THE ANSWER UNTIL EVERY CHECK HAS PASSED. The records may
# allow credits; arm_credits below must then also find the account's
# profile and a token. No token for the provider is projected into the
# pod, so a `credits` seat is still told that no credits launch is
# activated, and why.
#
# WHOSE ACCOUNT. The seat's actor is one row of the agents registry; the
# account is the one active `account:anthropic:` pool that `draws` that
# agent; the credits are the one active pool whose `provider_grant`
# names that account. Each is a published record, an agent has at most
# one account and an account one agent (boss-jobs pools.rs), so another
# account's credits are never looked at. None, two, or a read that did
# not answer is the login.
#
# A FAILED CREDITS TURN ENDS CREDITS FOR THE SEAT until its balance has
# been read again (`stopped`, this process's own; a restart costs one
# more try). Without it a refused balance the record still shows as
# money would be tried on every other turn. It is read through $ARGS, so
# car 06f9f2e5's recorded probe, which runs this program without it,
# still compiles.
billing_verdict='
  def instant: sub("\\.[0-9]+Z$"; "Z") | fromdateiso8601;
  def refusal($account; $pools):
    [$pools[] | select(.status == "active" and .provider_grant.account? == $account.name)] as $own
    | if ($own | length) != 1 then "no one active credits pool names \($account.name)" else
      $own[0] as $c
      | (try ($c | if .unit != "USD" then error("unit") else . end | {
            from: (.provider_grant.granted_at | instant), to: (.provider_grant.expires_at | instant),
            left: (.api_credit_balance.remaining | tonumber),
            read: (.api_credit_balance.read_at | instant),
            of: (.api_credit_balance.expires_at | instant)}) catch null) as $g
      | (try ($account.subscription_weekly_usage | {
            used: (.used_percent / 100), read: (.read_at | instant), reset: (.resets_at | instant)})
          catch null) as $w
      | if $g == null then "\($c.name) cannot be read"
        elif $now < $g.from or $now >= $g.to then "the grant of \($c.name) is not in its period"
        elif $g.of != $g.to or $g.read < $g.from or $g.read > $now
          then "the balance of \($c.name) was not read in this grant"
        elif $g.left <= 0 then "the balance of \($c.name) is spent"
        elif $g.read <= ($ARGS.named.stopped // 0)
          then "a credits turn ended (\($ARGS.named.stopped_why)) and the balance of \($c.name) has not been read since"
        elif $w == null or $w.read > $now or $w.read <= $now - 86400 or $w.reset <= $now
          then "the subscription pays first: \($account.name) has no weekly reading from the last day"
        elif $w.used <= 1 - ($w.reset - $w.read) / 604800
          then "the subscription pays first: \($account.name) is within its weekly pace"
        else null end
      end;
  .[0].data as $agents | .[1] as $pools
  | [$agents[] | select(.id == $actor or ((.aliases // []) | index($actor)) != null) | .id] as $me
  | if ($me | length) != 1 then {account: null, reason: "no one agent row names the seat"} else
    [$pools[] | select(.status == "active" and (.name | startswith("account:anthropic:"))
      and ((.draws // []) | index($me[0])) != null)] as $accounts
    | if ($accounts | length) != 1
      then {account: null, reason: "no one active account pool draws \($me[0])"}
      else {account: $accounts[0].name}
        + (if $requested != "credits" then {} else refusal($accounts[0]; $pools) as $why
          | if $why != null then {reason: $why}
            else {allowed: true, reason: "no credits launch is activated for this seat"} end end) end
    end'

# What Claude Code would use AHEAD of the login of this home, by name
# and never by value (its authentication precedence, read 2026-12-27):
# claude-b's home held an `apiKeyHelper` from 2026-12-17, so a turn on
# "the login" was in fact paid from credits.
#
# NO TURN IS LAUNCHED BESIDE ONE (review 67dc5cf7 F1). A variable is
# taken out of this process once, before the first pass, so no turn
# inherits it. A file is not this loop's to edit and Claude Code reads
# it for itself, so while one names a source the seat holds, before it
# takes work, and the billing beat says which. It is read again on the
# next pass.
login_rivals='CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY ANTHROPIC_AUTH_TOKEN ANTHROPIC_API_KEY CLAUDE_CODE_OAUTH_TOKEN ANTHROPIC_PROFILE ANTHROPIC_FEDERATION_RULE_ID'
drop_login_rivals() {
  local name
  for name in $login_rivals; do
    [ -n "${!name+set}" ] || continue
    unset "$name"
    say "$name is dropped from this seat's environment: its turns run on the login"
  done
}

# The first file that names such a source. Prints nothing when none
# does; a settings file that cannot be read is one.
ahead_of_login() {
  local file found
  for file in "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json" .claude/settings.json \
    .claude/settings.local.json /etc/claude-code/managed-settings.json; do
    [ -e "$file" ] || continue
    found=$(jq -r --arg names "$login_rivals" '
      if has("apiKeyHelper") then "apiKeyHelper"
      else ([(.env // {} | keys[]) as $k | select($names | split(" ") | index($k) != null) | $k][0]) // "none" end
    ' "$file" 2>/dev/null) && [ -n "$found" ] || found='unreadable settings'
    [ "$found" = none ] || { printf '%s\n' "$found"; return; }
  done
  file=${ANTHROPIC_CONFIG_DIR:-$HOME/.config/anthropic}
  if [ -e "$file/active_config" ] || [ -e "$file/configs/default.json" ]; then
    echo 'an active Anthropic profile'
  fi
}

# ONE COMMAND ON CREDITS. A profile named in ANTHROPIC_PROFILE outranks
# the login, and one that is active or called `default` does so for every
# session that shares its directory, tmux `dev` included. So the name and
# its directory are set on the turn's own command and nowhere else. The
# CLI keeps the access token it is given beside the profile, so the
# directory is a new one in memory, never the checkout or a volume that
# is kept, and it goes when the command returns. A named profile that
# fails is an error, never another payer. (Read 2026-12-28:
# code.claude.com/docs/en/authentication, "Anthropic profiles and
# federation credentials"; platform.claude.com/docs/en/manage-claude/
# wif-reference, "Credential precedence" and "File layout".)
#
# The profile is infra/dev/anthropic-profiles/<account>.json: ids, no
# secret. An account with no file there has no credits launch. Every field
# must be present, because the CLI fills an omitted one from the
# environment. The token is looked at, never opened.
profiles=${FACTORY_PROFILES:-$here/anthropic-profiles}
credits_dir=''
credits_env=()
credits_why=''
credits_stopped=0
credits_stopped_why=''
credits_out='credit balance too low'

drop_credits() {
  [ -z "$credits_dir" ] || rm -rf -- "$credits_dir"
  credits_dir=''
  credits_env=()
}

# A loop stopped by kill -9 runs no trap, so its last credits turn's
# directory stays, and the CLI may have left a short-lived access token
# in it. The next loop to start removes it before its first pass, whichever
# seat left it: a renamed seat would not find its own by name (review
# 0853ffd2). The name carries the loop's own process id: a directory whose
# loop still runs, in a test or a second pod session, is left alone.
drop_dead_credits() {
  local dir pid
  for dir in /dev/shm/boss-credits.*; do
    [ -d "$dir" ] && [ ! -L "$dir" ] && [ -O "$dir" ] || continue
    pid=${dir%.*}
    pid=${pid##*.}
    [[ $pid =~ ^[0-9]+$ ]] || continue
    # A number that was given to another program since is no loop.
    if [ "$pid" != "$$" ] && tr '\0' ' ' 2>/dev/null <"/proc/$pid/cmdline" | grep -q 'factory-loop\.sh'; then
      continue
    fi
    if rm -rf -- "$dir"; then
      say "removed $dir, left by a loop that has ended"
    else
      say "could NOT remove $dir, left by a loop that has ended; it may hold an access token"
    fi
  done
}

# Sets credits_env, the turn's own prefix, or credits_why and returns 1.
# The prefix is the CLI's, so every command the agent starts in that turn
# inherits the profile: a claude it runs is paid from credits too.
arm_credits() {
  local name=${1#account:anthropic:} token
  credits_why="$1 has no profile"
  [[ $name =~ ^[a-z0-9][a-z0-9-]*$ ]] && [ "$name" != default ] && [ -r "$profiles/$name.json" ] || return 1
  credits_why='no directory in memory can be made for the turn'
  [ "$(stat -f -c %T /dev/shm 2>/dev/null)" = tmpfs ] &&
    credits_dir=$(mktemp -d "/dev/shm/boss-credits.$seat_name.$$.XXXXXX" 2>/dev/null) &&
    mkdir "$credits_dir/configs" && cp "$profiles/$name.json" "$credits_dir/configs/$name.json" || {
    drop_credits
    return 1
  }
  credits_why="the profile of $1 is not a whole federation profile"
  token=$(jq -r '
    select(.version == "1.0" and .base_url == "https://api.anthropic.com"
      and (.organization_id | test("^[0-9a-f-]{36}$")) and (.workspace_id | test("^wrkspc_[0-9A-Za-z]+$"))
      and (.authentication | .type == "oidc_federation" and .identity_token.source == "file"
        and (.federation_rule_id | test("^fdrl_[0-9A-Za-z]+$"))
        and (.service_account_id | test("^svac_[0-9A-Za-z]+$"))))
    | .authentication.identity_token.path | select(startswith("/"))
  ' "$credits_dir/configs/$name.json" 2>/dev/null) && [ -n "$token" ] || {
    drop_credits
    return 1
  }
  credits_why="no token file at $token"
  [ -f "$token" ] && [ -r "$token" ] && [ -s "$token" ] || {
    drop_credits
    return 1
  }
  credits_why=''
  credits_env=(env "ANTHROPIC_CONFIG_DIR=$credits_dir" "ANTHROPIC_PROFILE=$name")
}

# Sets billing_json, which both of the turn's beats carry, and
# billing_held, the reason this pass launches no turn. `payer` is what
# the turn was LAUNCHED on, as `basis` says: the CLI does not name who
# paid and no provider reading is taken here. A held pass has no payer.
judge_billing() {
  local requested agents pools verdict ahead
  drop_credits
  credits_why=''
  requested=$(declared_claude_billing) || requested=invalid
  if ! agents=$(boss-api GET /api/agents 2>/dev/null) ||
    ! pools=$(boss-api GET /api/pools 2>/dev/null) ||
    ! verdict=$(jq -ces --arg actor "$actor" --arg requested "$requested" \
      --argjson now "$(date -u +%s)" --argjson stopped "$credits_stopped" \
      --arg stopped_why "$credits_stopped_why" "$billing_verdict" <<<"$agents $pools" 2>/dev/null) ||
    [ -z "$verdict" ]; then
    verdict='{"account":null,"reason":"the account records could not be read"}'
  fi
  ahead=$(ahead_of_login)
  billing_held=${ahead:+$ahead would be used ahead of the login}
  if [ -z "$billing_held" ] && [ "$(jq -r '.allowed == true' <<<"$verdict")" = true ]; then
    arm_credits "$(jq -r '.account' <<<"$verdict")"
  fi
  billing_json=$(jq -nc --arg requested "$requested" --arg held "$billing_held" --argjson v "$verdict" \
    --argjson armed "${#credits_env[@]}" --arg why "$credits_why" '
    {requested: $requested, payer: "subscription-login", basis: "launch"} + $v | del(.allowed)
    | if $armed > 0 then .payer = "api-credits" | del(.reason)
      elif $why != "" then .reason += ": " + $why else . end
    | if $requested == "invalid" then .reason = "the billing declaration is invalid or unreadable" else . end
    | if $held == "" then . else .payer = null | .held = $held end') &&
    [ -n "$billing_json" ] || {
    billing_json=null
    drop_credits
  }
  say "turn $turn billing: $billing_json"
}

# The end of a claude seat's conversation ends its packet: session-end.sh
# with the seat's mark taken off, the one end that hook does not keep
# open. Best-effort, like every write here; a packet this cannot end is
# ended by the six-hour clock.
end_session() {
  local why=$1 packet
  [ "$kind" = claude ] && [ -n "$session" ] || return 0
  packet=$(tr -d '[:space:]' <"$BOSS_HOOK_STATE/$session/packet" 2>/dev/null)
  [ -n "$packet" ] || return 0
  jq -nc --arg s "$session" --arg r "$why" --arg cwd "$PWD" \
    '{session_id: $s, reason: $r, cwd: $cwd, hook_event_name: "SessionEnd"}' |
    env -u BOSS_SEAT "$hooks/session-end.sh" >>"$log" 2>&1
  say "work-session $packet of seat $seat_name: ended ($why)"
}

# The restart note: reason, exit code, wait, log. Best-effort.
note_restart() {
  local reason=$1 code=$2 wait=$3 resets_at=${4:-} decision_rule=${5:-} sid stamp note_key
  stamp=$(date -u +%Y%m%dT%H%M%SZ)
  note_key=factory_restart_$stamp
  if ! sid=$(open_session) || [ -z "$sid" ]; then
    say "restart note NOT written: no open work-session for $actor could be read"
    return 0
  fi
  jq -n --arg k "$note_key" --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --arg by "$actor" \
    --arg reason "$reason" --argjson code "$code" --argjson wait "$wait" --arg log "$log" \
    --arg cli "$cli" --arg seat "$seat_name" --arg resets_at "$resets_at" --arg limit_rule "$decision_rule" \
    '{($k): ({at: $at, by: ($by + " factory-loop"), seat: $seat, reason: $reason, exit_code: $code,
      backoff_seconds: $wait, cli: $cli, log: $log}
      + (if $resets_at == "" then {} else {resets_at: $resets_at} end)
      + (if $limit_rule == "" then {} else {limit_rule: $limit_rule} end))}' >"$note_body"
  if boss-api PATCH "/api/jobs/$sid/metadata" "$note_body" >/dev/null 2>&1; then
    say "restart note $note_key written on work-session $sid"
  else
    say "restart note NOT written: PATCH /api/jobs/$sid/metadata refused or unreachable"
  fi
}

# The turn heartbeat: `last_active_at`, which the six-hour age-out reads,
# beside `factory_turn`, which marks it as the supervisor's. Best-effort,
# like the restart note. The END beat takes the turn's restart reason
# (empty for a clean turn) and the reset the CLI reported: a failed
# turn's end beat stamps no `last_active_at` and says what the turn came
# to instead (backlog 2d79f0f3; see the header).
heartbeat() {
  local phase=$1 failed_reason=${2:-} resets_at=${3:-} sid now
  if ! sid=$(open_session) || [ -z "$sid" ]; then
    say "heartbeat ($phase) NOT written: no open work-session for $actor could be read"
    return 1
  fi
  now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  # A pull seat's beat names the pass's pull outcome and run (35f828cf):
  # the supervisor's account of what it took, beside the executor's own.
  # It rides INSIDE `factory_turn`, so the write still changes only
  # `last_active_at` and that key, which a-silent-factory-holding-
  # claimed-work-is-alarmed ignores as the supervisor's; its handler's
  # pin reads `factory_turn: {` here, so the object stays spelled so and
  # the pull is added after it.
  # The conversation record (774cc869) rides inside it the same way, and
  # so does an end beat's outcome (2d79f0f3). `reads_switch` says THIS
  # process has stop_if_off: a loop runs the code it started with, and an
  # older one would never see the switch (318bd6d1).
  jq -n --arg at "$now" --arg phase "$phase" --argjson turn "$turn" --arg by "$actor" \
    --arg seat "$seat_name" --arg pull "$pull_outcome" --arg run "$pull_run" \
    --argjson billing "$billing_json" --argjson week "$weekly_json" \
    --argjson conv "$conv_json" --arg failed "$failed_reason" --arg resets_at "$resets_at" \
    --arg out "$credits_out" \
    '{last_active_at: $at,
      factory_turn: {turn: $turn, phase: $phase, seat: $seat, at: $at, by: ($by + " factory-loop"),
                     reads_switch: true}}
      | if $pull == "" then . else
          .factory_turn.pull = ({outcome: $pull} + (if $run == "" then {} else {run: $run} end)) end
      | if $conv == null then . else .factory_turn.conversation = $conv end
      | if $billing == null or $phase == "pull" then . else .factory_turn.billing = $billing end
      | if $week == null then . else .factory_turn.weekly_usage = $week end
      | if $phase != "end" then .
        elif $failed == "" then .factory_turn.outcome = "clean"
        else del(.last_active_at)
          | .factory_turn.outcome = (if $failed == $out then "credits-exhausted" else "failed" end)
          | .factory_turn.reason = $failed
          | if $resets_at == "" then . else .factory_turn.resets_at = $resets_at end end' \
    >"$beat_body"
  if ! boss-api PATCH "/api/jobs/$sid/metadata" "$beat_body" >/dev/null 2>&1; then
    say "heartbeat ($phase) NOT written: PATCH /api/jobs/$sid/metadata refused or unreachable"
    return 1
  fi
}

# How much of its week the seat's account has used, for the turn's beats
# and those of every pass until the next turn (backlog fb2592ae; David, 2026-12-17: know when an account is ahead
# of a pace it can keep). Read once, before the turn. It is a record: it
# decides nothing here, and an unread one never stops a turn.
weekly_usage() {
  local of=$session answer
  weekly_json=null
  if [ "$kind" = claude ]; then
    of=$cli
  elif [ -z "$session" ]; then
    # Codex records its limits in a conversation, and none has begun.
    return 0
  fi
  answer=$("${FACTORY_USAGE:-$here/weekly-usage.sh}" "$kind" "$of" 2>"$usage_err")
  # What it says beside its answer goes to the log: a warning that its copy
  # is stale costs no reading, and a refusal gives its reason there.
  log_turn <"$usage_err"
  # One object and nothing else is a reading; silence and words are not.
  weekly_json=$(jq -cs 'if length == 1 then .[0] | objects else empty end' <<<"$answer" 2>/dev/null)
  if [ -z "$weekly_json" ]; then
    say "turn $turn: weekly usage NOT read${answer:+: ${answer:0:200}}"
    weekly_json=null
  fi
}

# The conversation record (backlog 774cc869; see the header). The
# conversation this process knows of, and what the current turn read.
conv_id=''
conv_origin=''
conv_since=''
conv_since_s=0
conv_turns=0
conv_instr_base=''
conv_orders=''
conv_orders_turn=0
conv_json=null
turn_at=''
turn_at_s=0
turn_instr=''
turn_orders=''
instr_lines=''

# The files the seat's CLI loads its standing instructions from when a
# conversation begins, fixed for this process: the CLI inherits its cwd.
if [ -n "${FACTORY_INSTRUCTIONS:-}" ]; then
  read -r -a instr_files <<<"$FACTORY_INSTRUCTIONS"
elif [ "$kind" = codex ]; then
  instr_files=("${CODEX_HOME:-$HOME/.codex}/AGENTS.md" "$PWD/AGENTS.md")
else
  instr_files=("${CLAUDE_CONFIG_DIR:-$HOME/.claude}/CLAUDE.md" "$PWD/CLAUDE.md")
fi

# Each instruction file's sha256 now (`absent` or `unreadable` when it
# has none), one `<sha> <path>` line each, and their digest.
instructions_now() {
  local f sha
  instr_lines=''
  for f in "${instr_files[@]}"; do
    if [ ! -e "$f" ]; then
      sha=absent
    elif sha=$(sha256sum <"$f" 2>/dev/null); then
      sha=${sha%% *}
    else
      sha=unreadable
    fi
    instr_lines+="$sha $f"$'\n'
  done
  turn_instr=$(printf '%s' "$instr_lines" | sha256sum)
  turn_instr=${turn_instr%% *}
}

# The digest of the work-session's order keys, or empty when the read
# did not answer FOR that packet (rule 21.2): an answer that names
# another id, or no metadata object, is not a read of its orders.
orders_now() {
  local sid body keys
  turn_orders=''
  sid=$(open_session) && [ -n "$sid" ] || return 0
  body=$(boss-api GET "/api/jobs/$sid" 2>/dev/null) || return 0
  keys=$(jq -cS --arg id "$sid" '
    if .id == $id and (.metadata | type) == "object"
    then .metadata | with_entries(select(.key == "order"
      or (.key | startswith("david_order_"))
      or (.key | startswith("conductor_order_add_"))
      or (.key | startswith("coordinator_order_add_"))))
    else empty end' <<<"$body" 2>/dev/null)
  [ -n "$keys" ] || return 0
  turn_orders=$(printf '%s' "$keys" | sha256sum)
  turn_orders=${turn_orders%% *}
}

# A conversation this turn begins (`fresh`) or adopts (`pinned`).
conversation_begin() {
  conv_origin=$1
  conv_id=$session
  conv_since=$turn_at
  conv_since_s=$turn_at_s
  conv_turns=0
  conv_instr_base=$turn_instr
  conv_orders=''
  conv_orders_turn=0
}

# Before a CLI turn: count it into its conversation, judge the bounds,
# and set conv_json, which both of the turn's beats carry. Judged and
# said, never acted on (see the header).
conversation_observe() {
  local files why
  local -a due=()
  turn_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  turn_at_s=$(date -u +%s)
  instructions_now
  orders_now
  if [ -z "$resumed" ]; then
    conversation_begin fresh
  elif [ "$resumed" != "$conv_id" ]; then
    conversation_begin pinned
  fi
  conv_turns=$((conv_turns + 1))
  if [ -n "$turn_orders" ] && [ "$turn_orders" != "$conv_orders" ]; then
    conv_orders=$turn_orders
    conv_orders_turn=$conv_turns
  fi
  [ "$turn_instr" = "$conv_instr_base" ] || due+=(instructions-changed)
  [ "$conv_turns" -le "$renew_turns" ] || due+=(turns-over-bound)
  [ $((turn_at_s - conv_since_s)) -lt $((renew_hours * 3600)) ] || due+=(age-over-bound)
  files=$(printf '%s' "$instr_lines" |
    jq -Rnc '[inputs | select(length > 0) | capture("^(?<sha256>[^ ]+) (?<path>.*)$") | {path, sha256}]')
  conv_json=$(jq -nc --arg id "$conv_id" --arg origin "$conv_origin" --arg since "$conv_since" \
    --argjson turns "$conv_turns" --argjson files "${files:-[]}" --arg digest "$turn_instr" \
    --arg base "$conv_instr_base" --arg orders "$turn_orders" --argjson oturn "$conv_orders_turn" \
    --argjson bt "$renew_turns" --argjson bh "$renew_hours" \
    '{id: (if $id == "" then null else $id end), origin: $origin, since: $since, turns: $turns,
      instructions: {files: $files, digest: $digest, digest_at_since: $base},
      orders: (if $orders == "" then {digest: null, first_seen_turn: null}
        else {digest: $orders, first_seen_turn: $oturn} end),
      bounds: {turns: $bt, hours: $bh}, due: $ARGS.positional}' --args "${due[@]}")
  [ -n "$conv_json" ] || conv_json=null
  if [ "${#due[@]}" -gt 0 ]; then
    why=$(printf '%s, ' "${due[@]}")
    say "conversation ${conv_id:-(fresh, not yet named)} of seat $seat_name is due for renewal (${why%, }): recorded on factory_turn.conversation only - this loop does not renew a conversation yet (backlog 774cc869)"
  fi
}

# After a codex turn, the id its header named. A fresh conversation is
# named by it; an id other than the one resumed is a conversation the
# CLI began THIS turn, so the record starts again from the turn's reads.
conversation_named() {
  local seen=$1
  [ -n "$seen" ] || return 0
  if [ -z "$conv_id" ]; then
    conv_id=$seen
  elif [ "$seen" != "$conv_id" ]; then
    conv_origin=fresh
    conv_id=$seen
    conv_since=$turn_at
    conv_since_s=$turn_at_s
    conv_turns=1
    conv_instr_base=$turn_instr
    conv_orders=$turn_orders
    conv_orders_turn=0
    [ -z "$turn_orders" ] || conv_orders_turn=1
  fi
}

turn=0
failures=0
seat_alarm_failures=0
seat_alarm_reconcile=true
resume_failures=0
pull_outcome=''
pull_run=''
signer=''
# A pull whose run was not read back (B3): the newest run of the signer
# the record showed before it, '?' when the kept belief names none the
# loop can compare, or empty when nothing is held against the record.
unseen=''

# The next wait on the failure ladder: sets wait_s and counts the
# failure.
climb() {
  local i=$failures
  [ "$i" -ge "${#backoff[@]}" ] && i=$((${#backoff[@]} - 1))
  wait_s=${backoff[$i]}
  failures=$((failures + 1))
}

# Read a reset only from the limit lines that classified this failed
# turn (4d092b09). Accept an explicit UTC timestamp or the provider's
# UTC clock form, where the reset is the next occurrence unless the
# previous one fell within the retry ladder's maximum wait.
# The dated clock form, "resets Dec 7, 6am (UTC)", is the line Claude B's
# CLI printed on every turn from 2026-12-04T08:35Z (backlog 2d79f0f3),
# which the dateless form above never read: its year is the next such
# date at or after now, and a date just passed or not on the calendar
# reads no reset. Only the loop's own digits reach date.
# Do not hand arbitrary CLI prose to date or let a bad date park the
# seat past a weekly renewal. Ambiguous or missing times use the ladder.
# A reset read here only ever brings the next try forward (see the
# header): it is never a reason to wait past the ladder's step.
reported_limit_reset() (
  local now=$1 line candidate result='' hour minute day clock_age word month mday year i
  local absolute='(try again at|resets at)[[:blank:]]+([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z)([[:blank:].]|$)'
  local dated='resets[[:blank:]]+([a-z]{3,9})\.?[[:blank:]]+([0-9]{1,2}),?[[:blank:]]+([0-9]{1,2})(:([0-9]{2}))?([ap]m)[[:blank:]]+\(UTC\)[[:blank:]]*$'
  local clock='resets[[:blank:]]+([0-9]{1,2})(:([0-9]{2}))?([ap]m)[[:blank:]]+\(UTC\)[[:blank:]]*$'
  local -a months=(january february march april may june july august september october november december)
  shopt -s nocasematch
  while IFS= read -r line; do
    [ "${#line}" -le 4096 ] || continue
    if [[ $line =~ $absolute ]]; then
      candidate=$(date -u -d "${BASH_REMATCH[2]}" +%s 2>/dev/null) || continue
    elif [[ $line =~ $dated ]]; then
      word=${BASH_REMATCH[1]}
      mday=$((10#${BASH_REMATCH[2]}))
      hour=$((10#${BASH_REMATCH[3]}))
      minute=$((10#${BASH_REMATCH[5]:-0}))
      (( hour >= 1 && hour <= 12 && minute < 60 && mday >= 1 && mday <= 31 )) || continue
      if [[ ${BASH_REMATCH[6]} == pm ]]; then
        hour=$((hour % 12 + 12))
      else
        hour=$((hour % 12))
      fi
      # The month by its full name or its first three letters, nothing else.
      month=''
      for i in "${!months[@]}"; do
        [[ $word == "${months[i]}" || $word == "${months[i]:0:3}" ]] && month=$((i + 1))
      done
      [ -n "$month" ] || continue
      year=$(date -u -d "@$now" +%Y) || continue
      candidate=$(date -u -d "$(printf '%04d-%02d-%02dT%02d:%02d:00Z' "$year" "$month" "$mday" "$hour" "$minute")" +%s 2>/dev/null) || continue
      if (( candidate < now )); then
        candidate=$(date -u -d "$(printf '%04d-%02d-%02dT%02d:%02d:00Z' "$((year + 1))" "$month" "$mday" "$hour" "$minute")" +%s 2>/dev/null) || continue
      fi
    elif [[ $line =~ $clock ]]; then
      hour=$((10#${BASH_REMATCH[1]}))
      minute=$((10#${BASH_REMATCH[3]:-0}))
      (( hour >= 1 && hour <= 12 && minute < 60 )) || continue
      if [[ ${BASH_REMATCH[4]} == pm ]]; then
        hour=$((hour % 12 + 12))
      else
        hour=$((hour % 12))
      fi
      day=$((now - now % 86400))
      candidate=$((day + hour * 3600 + minute * 60))
      # A repeated clock report just after reset may still mean the old
      # occurrence, including when it fell just before UTC midnight.
      clock_age=$(((now - candidate + 86400) % 86400))
      (( clock_age > backoff[-1] )) || continue
      (( candidate > now )) || candidate=$((candidate + 86400))
    else
      continue
    fi
    (( candidate > now && candidate - now <= 7 * 86400 )) || continue
    [[ -z $result || $result == "$candidate" ]] || return 1
    result=$candidate
  done
  [ -n "$result" ] && printf '%s\n' "$result"
)

# The identity the seat signs as, resolved as `boss` resolves it
# (crates/orchestrators/boss-cli/src/identity.rs, review f8cbaa0e
# scenario M): BOSS_ACTOR, else the actor file — $BOSS_ACTOR_FILE when it
# names one, else $HOME/.config/boss/actor — each trimmed, and a blank
# value names nobody. Sets signer, or slot_why and returns 1.
resolve_signer() {
  local file
  signer=$(jq -rn --arg v "${BOSS_ACTOR:-}" '$v | gsub("^\\s+|\\s+$"; "")' 2>/dev/null)
  if [ -z "$signer" ]; then
    file=$(jq -rn --arg v "${BOSS_ACTOR_FILE:-}" '$v | gsub("^\\s+|\\s+$"; "")' 2>/dev/null)
    file=${file:-$HOME/.config/boss/actor}
    signer=$(jq -Rrs 'gsub("^\\s+|\\s+$"; "")' 2>/dev/null <"$file")
  fi
  [ -n "$signer" ] && return 0
  slot_why="nothing names the identity the pull would sign as (BOSS_ACTOR is blank and ${file:-the actor file} names nobody)"
  return 1
}

# The seat's own open runs, off the record (review 0d65ef4c B1; see the
# header). Sets held_runs to the ids, space-separated, of every open
# agent-run of the seat's agent whose `building` step has not ended, and
# returns 0; or sets slot_why and returns 1 when the record cannot
# answer. The agent is the registry row naming the seat's actor, and
# every name it goes by: `boss dispatch` places `building` on the
# REGISTERED id and signs the run with the login, so either one names
# the run as the agent's. The signer must be one of those names
# (review f8cbaa0e scenario M): a pull signed as anyone else opens a run
# that is another agent's, which this slot would never read back. The
# listing is read whole or not at all: a page cut short of its `.total`
# may hold the very run that holds the slot.
own_runs() {
  local agents names body
  held_runs=''
  slot_why=''
  agents=$(boss-api GET /api/agents 2>/dev/null) || {
    slot_why='the agents registry could not be read'
    return 1
  }
  names=$(jq -c --arg a "$actor" '
    [.data[]? | select([.id] + (.aliases // []) | any(.[]; . == $a))
      | .id, (.aliases // [])[]] | unique' <<<"$agents" 2>/dev/null)
  case $names in
    '' | '[]')
      slot_why="no agent row of the registry names $actor"
      return 1
      ;;
  esac
  # Asked for a word, not an exit code: jq-1.6 exits 0 on an input with
  # no document (backlog d96e38ab), and silence here must refuse.
  if [ "$(jq -r --arg s "$signer" 'if any(.[]; . == $s) then "own" else "other" end' <<<"$names" 2>/dev/null)" != own ]; then
    slot_why="the pull would sign as $signer, which is not a name of the agent row of seat actor $actor ($names): its run would be another agent's"
    return 1
  fi
  body=$(boss-api GET '/api/jobs?kind=agent-run&status=open&limit=500&full=false' 2>/dev/null) || {
    slot_why='the open agent-runs could not be read (unreachable or refused)'
    return 1
  }
  held_runs=$(jq -sr --argjson me "$names" '
    if length == 1 then .[0] else error("expected one listing") end
    | if (.data | type) != "array" or (.total | type) != "number" then error("not a listing")
    elif (.data | length) != .total then error("listing does not match its total")
    elif any(.data[]; (.steps | type) != "array") then error("run steps are unreadable")
    else [.data[] | . as $run
      | select(any(.steps[]?; .spec_slug == "building"
          and (.status == "pending" or .status == "ready" or .status == "active")
          and ((.assignee_id as $h | any($me[]; . == $h))
            or ($run.metadata.agent as $g | any($me[]; . == $g)))))
      | .id] | join(" ") end' <<<"$body" 2>/dev/null) || {
    held_runs=''
    slot_why='the open agent-runs listing was not whole (missing steps, cut short of its total, or not a listing)'
    return 1
  }
  return 0
}

# The control an empty listing is trusted beside (review f8cbaa0e B3):
# the same door, asked for the newest run of ANY status the signer
# signed. Sets control_run to its id and returns 0 only when the answer
# lists one signed by the signer; otherwise sets slot_why and returns 1,
# because a door that cannot show this identity's runs answers an empty
# listing whether a run holds the slot or not.
seen_runs() {
  local q body
  control_run=''
  q=$(jq -rn --arg a "$signer" '{agent: $a} | tojson | @uri')
  body=$(boss-api GET "/api/jobs?kind=agent-run&order=newest&limit=1&full=false&metadata=$q" 2>/dev/null) || {
    slot_why="the control read of runs signed by $signer could not be read (unreachable or refused)"
    return 1
  }
  control_run=$(jq -r --arg a "$signer" '
    if (.total | type) == "number" and .total > 0 and (.data | type) == "array"
      and (.data[0].metadata.agent? == $a)
    then .data[0].id // empty else empty end' <<<"$body" 2>/dev/null)
  [ -n "$control_run" ] && return 0
  slot_why="the record lists no run of any status signed by $signer, so an empty listing cannot be told from a read that cannot see its runs (a denied scope, or a wrong or dark instance, answers 200 with nothing in it)"
  return 1
}

write_held_prompt() {
  if {
    cat "$prompt_file" &&
      printf '\n## Held work at turn start\n\nHeld runs to finish: %s\n' "$1"
  } 2>/dev/null >"$turn_prompt"; then
    turn_from=$turn_prompt
  else
    say "pass $turn: held work could not be added to $turn_prompt; running the standing prompt alone"
  fi
}

# Enrich the standing prompt even when the slot is unknown. The role
# can still reconcile other work and report; this read claims nothing.
standing_prompt() {
  local judgment
  judgment='unknown.'
  if resolve_signer && own_runs; then
    if [ -n "$held_runs" ]; then
      judgment=$held_runs
    elif seen_runs; then
      judgment='none.'
    fi
  fi
  if [ "$judgment" = 'unknown.' ]; then
    say "pass $turn: held runs unknown - $slot_why"
  fi
  write_held_prompt "$judgment"
}

# The kept belief that a pull's run was not read back (B3; see the
# header). Loaded from beside the log when the process holds none, so a
# restart keeps it; a file there that names no run is '?', which only a
# run of the agent seen building clears. Anything but a run id is '?' too
# (review 2d18db68 N11, backlog a569e6b2): a corrupt file was compared as
# a run id, never matched the control, and so released the hold.
load_unseen() {
  [ -z "$unseen" ] || return 0
  [ -e "$unseen_file" ] || [ -L "$unseen_file" ] || return 0
  unseen=$(tr -d '[:space:]' 2>/dev/null <"$unseen_file")
  [[ $unseen =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] || unseen='?'
}

clear_unseen() {
  [ -n "$unseen" ] || return 0
  unseen=''
  rm -f "$unseen_file" 2>/dev/null
  if [ -e "$unseen_file" ] || [ -L "$unseen_file" ]; then
    say "pass $turn: $1, but $unseen_file cannot be removed: the seat keeps holding until it can"
  else
    say "pass $turn: $1; the seat no longer holds for an unseen pull"
  fi
}

# Every pass that cannot judge its slot: no pull, no turn, the ladder
# and a restart note.
unjudged() {
  pull_outcome=unknown
  turn_from=''
  climb
  say "pass $turn: the slot is NOT judged - $slot_why; nothing is pulled and nothing is run until the record answers (next pass in ${wait_s}s, failure $failures in a row)"
  note_restart "seat slot not judged: $slot_why" null "$wait_s"
}

# A pull seat's pass, before its turn (35f828cf; see the header). Sets
# pull_outcome (held, pulled, empty, full, refused or unknown) and pull_run,
# and turn_from: the prompt this pass's turn is handed, or empty when
# the pass runs no turn (wait_s then says how long until the next).
pull_pass() {
  local rc why
  load_unseen
  if ! resolve_signer || ! own_runs; then
    unjudged
    return 0
  fi
  if [ -n "$held_runs" ]; then
    clear_unseen "the record lists run(s) $held_runs of the seat's agent building"
    pull_outcome=held
    pull_run=${held_runs%% *}
    write_held_prompt "$held_runs"
    say "pass $turn: the slot is held by run(s) $held_runs, whose building step is open: this turn finishes it under the seat's prompt, and nothing is pulled"
    return 0
  fi
  if ! seen_runs; then
    unjudged
    return 0
  fi
  if [ -n "$unseen" ]; then
    if [ "$unseen" != '?' ] && [ "$control_run" != "$unseen" ]; then
      clear_unseen "the record now lists run $control_run signed by $signer, newer than run $unseen the unseen pull was judged against"
    else
      if [ "$unseen" = '?' ]; then
        why="a run of its agent building ($unseen_file names no run to compare)"
      else
        why="a run of its agent building, or a run signed by $signer newer than $unseen"
      fi
      slot_why="a pull opened a run that was not read back; the seat holds until the record lists $why"
      unjudged
      return 0
    fi
  fi
  # The brief and the door's words are kept beside the log; a place the
  # loop cannot write is its own trouble, not the door's refusal (review
  # f8cbaa0e N7), and nothing is claimed before it is known. The turn's
  # prompt is the third place, checked with the other two (review
  # 2d18db68 N10): unchecked, a pull claimed a step whose turn was then
  # handed nothing.
  if ! { : >"$pulled" && : >"$pull_err" && : >"$turn_prompt"; } 2>/dev/null; then
    slot_why="the pulled brief cannot be kept beside the log ($pulled, $pull_err, $turn_prompt)"
    unjudged
    return 0
  fi
  # THE PULL WAITS FOR ROOM ITSELF (design 3425caf6 D3, D4). A bare pull
  # at a full pool files a run and ends it every pause, about one a
  # minute; with --wait it files one, then reads room every 15 s for at
  # most 20 minutes and pulls again when there is some. The seat holds no
  # run meanwhile, and a pass that runs no turn reads no order either
  # way. What the wait costs: work that needs no room and turns ready
  # during it is seen when the wait ends, not at the next pause.
  BOSS_ACTOR=$signer boss dispatch --next --wait >"$pulled" 2>"$pull_err"
  rc=$?
  log_turn <"$pull_err"
  # 75 is no room (design 3425caf6 D4): the run the pull opened was
  # ended and its step handed back, so the seat holds nothing. That is
  # no admissible work, not a failed turn: the seat's pause, no note,
  # and the ladder back at its foot. The door's words are in the log.
  if [ "$rc" -eq 75 ]; then
    failures=0
    pull_outcome=full
    turn_from=''
    wait_s=$pause
    say "pass $turn: the pull found no room, ended its run and handed its step back; no admissible work, next pull in ${wait_s}s"
    return 0
  fi
  if [ "$rc" -ne 0 ]; then
    # The door's own words: its error line, else its last line.
    why=$(sed -n '/^Error: /{s/^Error: //p;q}' "$pull_err")
    [ -n "$why" ] || why=$(sed '/^[[:space:]]*$/d' "$pull_err" | tail -n 1)
    pull_outcome=refused
    turn_from=''
    climb
    say "pass $turn: station pull REFUSED (exit $rc): ${why:-the door said nothing}; the same door again in ${wait_s}s (failure $failures in a row)"
    note_restart "station pull refused: ${why:-the door said nothing}" "$rc" "$wait_s"
    return 0
  fi
  failures=0
  if ! [ -s "$pulled" ]; then
    pull_outcome=empty
    turn_from=''
    wait_s=$pause
    say "pass $turn: no admissible work at the seat's stations; no turn, next pull in ${wait_s}s"
    return 0
  fi
  pull_outcome=pulled
  # The run this pull opened, read back off the record rather than out
  # of the brief's prose (review 0d65ef4c B, N3). Not read back, the
  # seat HOLDS (review f8cbaa0e B3): the turn is still handed the brief,
  # because its step is claimed, but nothing more is pulled until the
  # record shows a run of the agent — a read that missed this run would
  # miss it again next pass.
  if own_runs && [ -n "$held_runs" ]; then
    pull_run=${held_runs%% *}
    say "pass $turn: pulled run $pull_run through the station door; it holds the slot until its building step ends"
  else
    unseen=$control_run
    printf '%s\n' "$control_run" >"$unseen_file" 2>/dev/null ||
      say "pass $turn: the unseen pull could not be kept at $unseen_file: a restart of this loop forgets it"
    say "pass $turn: the run this pull opened was not read back (${slot_why:-the record lists no open run of $actor}); the turn is handed the brief because its step is claimed, and the seat HOLDS - nothing more is pulled until the record lists a run of its agent building, or a run signed by $signer newer than $control_run"
  fi
  # The write is checked too (N10): a place that stopped being writable
  # after the check, or a full volume, would hand the turn a prompt with
  # no brief in it. The step is claimed by then, so the pass runs no
  # turn and says what landed — the claim, its run when it was read back,
  # and the brief kept in $pulled — and the run holds the slot, so the
  # next pass is that run's turn under the seat's own prompt. The status
  # is read after, never through `if !`: bash 5.2 answers a negated group
  # whose own redirection fails as if it had succeeded (measured
  # 2026-11-21 on the pod's 5.2.15, `! { :; } >dir` takes no branch).
  {
    cat "$prompt_file" &&
      printf '\n## This turn'\''s step\n\nThe seat pulled this step from its station with `boss dispatch --next` (infra/dev/factory-loop.sh, backlog 35f828cf): it is claimed as you and it is this turn'\''s work. Build it under the brief below; the turn rules above still hold.\n\n' &&
      cat "$pulled"
  } 2>/dev/null >"$turn_prompt"
  rc=$?
  if [ "$rc" -ne 0 ]; then
    turn_from=''
    climb
    why="the pulled step is claimed (run ${pull_run:-not read back}) but its turn prompt $turn_prompt could not be written; its brief is kept at $pulled, and the claimed run's turn runs under the seat's prompt"
    say "pass $turn: $why (next pass in ${wait_s}s, failure $failures in a row)"
    note_restart "seat turn prompt not written: $why" null "$wait_s"
    return 0
  fi
  turn_from=$turn_prompt
}

# The end of every pass: the bound, then the wait.
end_pass() {
  if [ "$max_turns" -gt 0 ] && [ "$turn" -ge "$max_turns" ]; then
    say "stopping after $turn turn(s) (FACTORY_MAX_TURNS)"
    end_session "seat loop stopped after $turn turn(s) (FACTORY_MAX_TURNS)"
    exit 0
  fi
  "$sleep_cmd" "$wait_s"
}

# A claude seat stopped by a signal — a pod roll's TERM, a tmux
# kill-session's HUP, a ^C — ends its conversation's packet on the way
# out, so the record never shows a stopped seat as an open session for
# the six hours the silent-session clock would take to say otherwise.
# Bash runs the trap once the turn in flight returns.
stop() {
  say "stopped by SIG$1"
  end_session "seat loop stopped by SIG$1"
  exit $((128 + $2))
}

# A SEAT IS STOPPED BY A SWITCH ITS OWN LOOP READS, never by a signal: a
# kill costs the turn in flight (design d7d6420a D2, David 2026-11-30;
# backlog 318bd6d1). Read at the top of every pass, before a pull or a
# turn, so the turn running when it was thrown ends first, and so does the
# wait after it: that wait stays ONE sleep child, because the recovery
# grant's guarded kill matches it. A file is a stop whatever it holds, as
# it is to the boot; one written by hand is empty and names nobody. Only
# this seat's own name is read here.
seat_switch=$HOME/.config/boss/seat-off/$seat_name
stop_if_off() {
  [ -e "$seat_switch" ] || return 0
  local by
  by=$(jq -r '"by \(.by // "an unnamed hand"): \(.why // "no reason given")"
    | gsub("\\s+"; " ") | .[:300]' "$seat_switch" 2>/dev/null)
  say "seat $seat_name is switched off ${by:-by an unnamed hand}; stopping after $turn turn(s) ($seat_switch)"
  heartbeat stopped
  end_session "seat $seat_name switched off between turns"
  exit 0
}

if [ "$kind" = claude ]; then
  trap 'stop HUP 1' HUP
  trap 'stop INT 2' INT
  trap 'stop TERM 15' TERM
  trap drop_credits EXIT
fi

[ "$kind" != claude ] || drop_dead_credits
# Set while a held pass has named a conversation no turn has begun.
session_unbegun=''
[ "$kind" != claude ] || drop_login_rivals
# The last weekly reading: a pass that runs no turn repeats it, since a beat
# replaces `factory_turn` whole, and `read_at` in it says how old it is.
weekly_json=null

while :; do
  rotate_log
  pull_outcome=''
  pull_run=''
  billing_json=null
  stop_if_off
  turn=$((turn + 1))
  if [ "$kind" = claude ]; then
    judge_billing
    if [ -n "$billing_held" ]; then
      # Before any work is taken, and on the record: a cold seat's packet
      # is opened for the conversation its first launched turn begins.
      if [ -z "$session" ]; then
        session=$(cat /proc/sys/kernel/random/uuid)
        session_unbegun=yes
      fi
      own_session
      heartbeat billing
      say "pass $turn: $billing_held; no turn for $seat_name, next check in ${pause}s"
      wait_s=$pause
      end_pass
      continue
    fi
  fi
  turn_from=$prompt_file
  if [ "$seat_pull" = next ]; then
    pull_pass
    if [ -z "$turn_from" ]; then
      # A pass that runs no turn still says the supervisor is alive.
      heartbeat pull
      end_pass
      continue
    fi
  elif [[ $seat_prompt == "$here/../../infra/dev/factory-drain.md" ]]; then
    standing_prompt
  fi
  resumed=$session
  [ -z "$session_unbegun" ] || resumed=''
  if [ "$kind" = claude ]; then
    # The loop names the conversation itself, so the id is known before
    # the turn prints anything: a fresh turn creates it, every later one
    # resumes it. `auto` is the permission mode the interactive seats
    # run under; -p has nobody to answer a prompt either.
    if [ -n "$resumed" ]; then
      cmd=("$cli" -p --permission-mode auto --resume "$session")
    else
      [ -n "$session_unbegun" ] || session=$(cat /proc/sys/kernel/random/uuid)
      session_unbegun=''
      cmd=("$cli" -p --permission-mode auto --session-id "$session")
    fi
  elif [ -n "$session" ]; then
    cmd=("$cli" exec resume -c "$policy" "$session" -)
  else
    cmd=("$cli" exec -c "$policy" -)
  fi
  [ "$kind" = claude ] && own_session
  conversation_observe
  weekly_usage
  # A credits turn nobody can read on the record is not launched.
  if ! heartbeat start && [ "${#credits_env[@]}" -gt 0 ]; then
    drop_credits
    billing_json=$(jq -c '.payer = "subscription-login"
      | .reason = "the start beat that names the payer was not written"' <<<"$billing_json")
    say "turn $turn billing: $billing_json"
  fi
  say "turn $turn: ${cmd[*]} < $turn_from"
  timeout --kill-after=60 "$turn_timeout" "${credits_env[@]}" "${cmd[@]}" <"$turn_from" 2>&1 | tee "$turn_out" | log_turn
  code=${PIPESTATUS[0]}
  on_credits=${#credits_env[@]}
  drop_credits

  # The header's own line, in the turn's first lines, first match only.
  # Codex's only: a claude seat's id is the one the loop chose.
  if [ "$kind" = codex ]; then
    seen=$(sed -n '1,40{/^session id: [0-9a-fA-F-]\{36\}$/{s/^session id: //p;q}}' "$turn_out")
    if [ -n "$seen" ] && [ "$seen" != "$session" ]; then
      session=$seen
      resume_failures=0
    fi
    conversation_named "$seen"
  fi
  seat_alarm_session=$session

  cli_errors=$(grep -E "$err_re" "$turn_out")
  reason=''
  limit_lines=''
  reset_at=''
  classify_limit_turn
  say "turn $turn limit rule: $limit_rule"
  if [ -z "$reason" ] && [ "$code" -ne 0 ]; then
    reason="exit $code"
  fi
  # Any failed credits turn sends the next one to the login (see
  # billing_verdict). A balance the provider refused is not a failed turn
  # besides: no rung, no note, no alarm. Its end beat and the billing
  # reason of the turns after it are the record. The words are the
  # reader's; a turn it did not decide takes the ladder once.
  if [ "$on_credits" -gt 0 ] && [ -n "$reason" ]; then
    if [ "$credit_exhausted" = true ]; then
      reason=$credits_out
      limit_lines=''
    fi
    credits_stopped=$(date -u +%s)
    credits_stopped_why=$reason
  fi
  reset=''
  if [ -n "$reason" ] && [ -n "$limit_lines" ] && now=$(date -u +%s) &&
    reset=$(reported_limit_reset "$now" <<<"$limit_lines"); then
    reset_at=$(date -u -d "@$reset" +%Y-%m-%dT%H:%M:%SZ) || reset=''
  else
    reset=''
  fi
  # The end beat, once the turn is judged and before anything below can
  # drop the conversation it lands on: a failed turn's stamps no
  # `last_active_at` (2d79f0f3; see the header).
  heartbeat end "$reason" "$reset_at"

  if [ -z "$reason" ]; then
    failures=0
    resume_failures=0
    say "turn $turn ended cleanly; next turn in ${pause}s"
    wait_s=$pause
  elif [ "$reason" = "$credits_out" ]; then
    say "turn $turn stopped: the provider says the credit balance is too low; the next turn runs on the login in ${pause}s, and this is not a failed turn"
    wait_s=$pause
  else
    # Only a failure ON THE ID counts toward dropping it (N3): the CLI's
    # own error line names an unknown or expired id, and the turn was not
    # a limit. A limit or any other failure leaves the count alone.
    if [ -n "$resumed" ] && [ "$resumed" = "$session" ] &&
      [ "$reason" != 'model rate or capacity limit' ] &&
      grep -Eiq "$resume_re" <<<"$cli_errors"; then
      resume_failures=$((resume_failures + 1))
      if [ "$resume_failures" -ge 2 ]; then
        say "dropping resume id $session: $resume_failures resumed turns failed on the id itself (unknown or expired); the next turn starts fresh"
        end_session "seat loop dropped conversation $session: its CLI no longer has it"
        session=''
        resume_failures=0
      fi
    fi
    climb
    # A reported reset brings the next try forward, never pushes it past
    # the ladder's step: a limit can be reset early (2d79f0f3).
    if [ -n "$reset" ] && (( reset - now < wait_s )); then
      wait_s=$((reset - now))
    fi
    say "turn $turn FAILED ($reason, exit $code); relaunching in ${wait_s}s (failure $failures in a row)${reset_at:+; the CLI reports its limit resets at $reset_at, and the seat keeps trying before then in case it is reset early}"
    note_restart "$reason" "$code" "$wait_s" "$reset_at" "$limit_rule"
  fi

  [ "$reason" = "$credits_out" ] || seat_alarm_observe "$reason" "$code" "${reset_at:-}"
  end_pass
done
