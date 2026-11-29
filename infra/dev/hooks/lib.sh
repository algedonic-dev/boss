# infra/dev/hooks/lib.sh — what the five Claude Code hooks share.
# Sourced, never run. bash: the hooks are `#!/usr/bin/env bash`.
#
# THE SHOP FLOOR (design 511fa7d4, decided 2026-09-18; car 2b of
# c87fb59b, backlog da925366). An operator's session and the runs it
# dispatches are packets; these hooks are what write them, from the
# events Claude Code fires (.claude/settings.json, project scope):
#
#   SessionStart      session-start.sh   files the work-session packet
#   UserPromptSubmit  prompt-submit.sh   heartbeat: last_active_at,
#                                        prompt_count (the prompts counted
#                                        under its lock) — NEVER the prompt;
#                                        onto a successor when its packet
#                                        has ended (75c13c8f), adopting an
#                                        open continuation first
#                                        (1dee1804); then prints
#                                        the packet's working window
#                                        (boss session window)
#   PreToolUse Agent  agent-start.sh     boss dispatch <session> --from-hook
#   PostToolUse Agent agent-stop.sh      boss dispatch <run> --report
#   SessionEnd        session-end.sh     completes `active` (ended = clean)
#
# THE ONE RULE: every hook exits 0, and prints nothing on stdout that
# is not the door's own answer. Exit 2 blocks the operator's action;
# on SessionStart and UserPromptSubmit anything on stdout is added to
# the model's context. So an unreachable system of record, a missing
# `boss`, a payload that is not JSON — each is one line in the journal
# and exit 0. Visibility is best-effort; the executor never waits on it
# (CLAUDE.md §Diagnosis: an arm that needs the patient is not an arm).
# A session the hooks could not close is closed by the clock rule
# `work-session-ends-when-silent` six hours after its last heartbeat.
#
# WHO THE HOOKS SIGN AS: nothing here signs anything. `boss` and
# `boss-api` read BOSS_ACTOR, else the actor file, the way every verb
# does (identity.rs); the hooks only read the same to name the actor on
# the packet. Unnamed, the door refuses the write and the hook logs
# that refusal — never a fallback identity.
#
# STATE: one directory per Claude session id under BOSS_HOOK_STATE
# (default $XDG_STATE_HOME/boss/sessions, i.e. ~/.local/state/boss/
# sessions): `packet` holds the work-session id, `prompts` that id and
# the count it is at (remember), `runs/<tool_use_id>` the run each Agent
# call opened, `lock` the prompt hook's ownership of a successor and of
# the count (session_lock). Cleared at SessionEnd. Pinned by
# crates/core/boss-testing/tests/dev_hooks_sh.rs with a stub `boss` on
# PATH (the shim/launcher tests' idiom).
set -u

# shellcheck source=infra/lib/jq.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")/../../lib" && pwd)/jq.sh"

hook_name="${hook_name:-$(basename "$0" .sh)}"
state_root="${BOSS_HOOK_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/boss/sessions}"

# One line to the pod journal (logger, when there is one) and stderr —
# stderr is the debug log, never the model's context.
log() {
  logger -t "boss-hook" -- "$hook_name: $*" 2>/dev/null || true
  printf 'boss-hook %s: %s\n' "$hook_name" "$*" >&2
}

# Best-effort exit: log the reason, exit 0. Never exit 2.
bail() {
  log "$*"
  exit 0
}

# The payload, read once. A payload that is not JSON is a bail.
read_payload() {
  payload=$(cat 2>/dev/null || true)
  command -v jq >/dev/null 2>&1 || bail "jq is not on PATH — nothing recorded"
  # An EMPTY payload is what a closed stdin leaves, and `jq -e` reads
  # it as JSON (d96e38ab) — the hook would then record nothing and say
  # nothing, which is the failure bail() exists to make audible.
  jq_doc_text "$payload" \
    || bail "the hook payload is empty — nothing recorded"
  printf '%s' "$payload" | jq -e . >/dev/null 2>&1 || bail "the hook payload is not JSON — nothing recorded"
}

# A string field off the payload, empty when absent or null.
field() {
  printf '%s' "$payload" | jq -r "$1 // empty" 2>/dev/null || true
}

# Sets `dir`: the session's state directory, from the payload's
# session_id. A setter, not a printer, so its bail is the hook's exit
# and not a subshell's.
session_dir() {
  local sid
  sid=$(field .session_id)
  [ -n "$sid" ] || bail "the payload names no session_id"
  # A session id is a filename here: refuse anything that is not one.
  case "$sid" in */*|.|..) bail "session_id $sid is not a filename" ;; esac
  dir="$state_root/$sid"
}

# Sets `packet`: the work-session the session-start hook remembered
# under `dir`, or empty.
session_packet() {
  packet=""
  [ -s "$dir/packet" ] && packet=$(tr -d '[:space:]' < "$dir/packet")
  true
}

# Sets `actor`: the id the way identity.rs reads it — BOSS_ACTOR, else
# the actor file. Empty means unnamed.
actor_id() {
  actor=$(printf '%s' "${BOSS_ACTOR:-}" | tr -d '[:space:]')
  [ -n "$actor" ] || actor=$(head -n1 "${BOSS_ACTOR_FILE:-$HOME/.config/boss/actor}" 2>/dev/null | tr -d '[:space:]' || true)
  true
}

# Replaces `$dir/$1` with the line `$2`, whole or not at all: a new
# file renamed over it, so an exit or a failed write leaves the old line
# and a reader never sees half of one. Logs and returns 1 when the line
# is not there. A directory under that name is refused first, because
# `mv` would move the file INTO it and succeed.
save_state() {
  local new="$dir/$1.$$"
  if [ ! -d "$dir/$1" ] \
     && { printf '%s\n' "$2" > "$new" && mv -f "$new" "$dir/$1"; } 2>/dev/null; then
    return 0
  fi
  rm -f "$new" 2>/dev/null
  log "$dir/$1 could not be saved"
  return 1
}

# Points this session at work-session `$1`, its prompt count at `$2` —
# ONE transition, because a target whose count is another packet's beats
# a smaller number over a larger one (review dfb11dd6, 2026-11-28: the
# pointer was switched, the counter's failed write was ignored, and a
# continuation holding 41 was sent 8). The count goes first and NAMES
# the packet it counts for, so a failure or an exit between the two
# writes leaves the session on its old packet with a count no reader
# takes for that packet's (session_count): the next prompt judges the
# old packet again and makes the whole change. Returns 1 when it did
# not finish.
remember() {
  save_state prompts "$1 $2" && save_state packet "$1"
}

# Sets `count`: the prompts saved for `$packet`, or empty when what is
# saved counts for another packet, names none, or cannot be read.
session_count() {
  local of="" n=""
  count=""
  { read -r of n < "$dir/prompts"; } 2>/dev/null || true
  [ "$of" = "$packet" ] || return 0
  case "${n:-empty}" in empty|*[!0-9]*) ;; *) count=$n ;; esac
}

now_utc() { date -u +%Y-%m-%dT%H:%M:%SZ; }

need_boss() {
  command -v boss >/dev/null 2>&1 || bail "boss is not on PATH — nothing recorded"
}

# Takes this session's own lock, `$dir/lock` on fd 9, held until the
# hook exits; returns 1 when it cannot. A successor is READ, JUDGE,
# FILE, REMEMBER, and the review of car 8e841219 (run 0789f632,
# 2026-11-18) ran two prompt hooks of one session at once: each read
# the one ended packet, each filed a successor and beat it, the session
# remembered only the last, and the other stood open on the record with
# nothing but the clock to end it. The lock makes that transition one
# hook's at a time. The caller reads what the session remembers AFTER
# taking it — a packet read before the wait is the belief the wait
# exists to replace. Five seconds, inside the hook's ten-second timeout
# in .claude/settings.json, so a waiting prompt still beats. No `flock`
# (macOS has none), no lock file, or a holder past the wait: logged,
# and the caller files nothing and counts nothing (review 1099f09f,
# 2026-11-29): it beats the instant alone, so where the lock cannot be
# taken at all, prompt_count stays where it was.
session_lock() {
  if ! command -v flock >/dev/null 2>&1; then
    log "flock is not on PATH — the session's lock cannot be taken"
    return 1
  fi
  # Braced, so the stderr redirect is the open's alone and not the hook's
  # for the rest of its life.
  if ! { exec 9>>"$dir/lock"; } 2>/dev/null; then
    log "cannot open $dir/lock"
    return 1
  fi
  if ! flock -w 5 9; then
    log "another hook of this session held its lock past 5 s"
    return 1
  fi
}

# Adopts the open continuation of the ended packet `$1`, whose body is
# `$2`: the newest OPEN work-session naming `$1` under any of the three
# link keys written today — `previous_session` (what `boss handoff`
# sends a writer to file when a session has closed; handoff.rs,
# infra/dev/drain.md), `predecessor` (file_session below) and
# `previous_work_session` (continuation c8918260, 2026-10-24) — that the
# same filer opened (backlog 1dee1804). Until this, the hook filed a
# fresh successor beside a continuation already open, and the
# continuation, the one holding the handoff, aged out six hours after it
# opened with no heartbeat ever reaching it: 8228e66b's defect, which
# car 8e841219 did not carry.
#
# THREE ANSWERS, because "none" must be measured (review b138eb0e,
# 2026-11-28). 0: adopted — remembered under `dir` with the prompt count
# the continuation already holds, `packet` set. 1: CONFIRMED none — the
# one answer on which the caller may file a successor. 2: not known, or
# known and not remembered — logged, the session stays on `$1` for the
# next prompt to ask again, and the caller files nothing, because a
# successor filed on a read that could not see the continuation is the
# defect itself (builder rule 21.2). The car under review filed on a
# failed or short read as on an empty one, and its own short-read
# fixture held the continuation in the page it called empty.
#
# THE SAME FILER is `opened_by`, which admission stamps from the signed
# caller and the metadata PATCH refuses (opened_by.rs; jobs.rs) — never
# `metadata.actor`, a free string any writer may PATCH onto a session of
# its own to take this one's heartbeat (finding 1). An alias counts only
# by the agents registry's say: the filer is the ended packet's
# `opened_by` plus every id the registry row holding it ties to it, the
# expansion `GET /api/jobs/assignments?for=me` makes (me.rs), read whole
# or not at all. An ended packet or a continuation with no `opened_by`
# (filed before 958edca6 stamped it) has no filer to compare, so it is
# answer 2, not a guess either way.
#
# BOUNDED, AND EACH READ PROVES ITSELF: one registry read, one control
# read — a work-session this filer opened must be visible, since `$1`
# is one, so a denied scope's empty answer cannot pass as "none" — and
# one containment read per link key (`metadata=`, jobs.rs), at most 50
# rows, every row naming `$1` under that key, or the filter was not
# applied. Each answer is reduced to id, status, filer, last beat and
# count before it is kept: a work-session nears its event bound at
# hundreds of KB, past what one argv string may carry.
adopt_successor() {
  local ended="$1" body="$2" owner owners rows q key got found="" pick next count
  owner=$(printf '%s' "$body" | jq -r '.metadata.opened_by | strings' 2>/dev/null)
  if [ -z "$owner" ]; then
    continuation_unknown "$ended" "it names no opened_by, so no session can be shown to be its filer's"
    return 2
  fi
  if ! rows=$(boss-api GET "/api/agents" 2>/dev/null) || ! jq_doc_text "$rows" \
     || ! owners=$(printf '%s' "$rows" | jq -c --arg o "$owner" '
          if (.data | type) == "array" and (.data | length) == .total then
            [$o] + [.data[] | select(.id == $o or any(.aliases[]?; . == $o)) | .id, .aliases[]?]
            | map(strings) | unique
          else error("short") end' 2>/dev/null); then
    continuation_unknown "$ended" "the agents registry was not read whole, so the ids $owner signs under are not known"
    return 2
  fi
  q=$(jq -rn --arg o "$owner" '{opened_by: $o} | tojson | @uri')
  if ! rows=$(boss-api GET "/api/jobs?kind=work-session&limit=1&metadata=$q" 2>/dev/null) || ! jq_doc_text "$rows" \
     || ! printf '%s' "$rows" | jq -e --arg o "$owner" '
          (.total | type) == "number" and .total >= 1
          and (.data | type) == "array" and (.data | length) >= 1
          and all(.data[]; .metadata.opened_by == $o)' >/dev/null 2>&1; then
    continuation_unknown "$ended" "the work-sessions $owner opened could not be read, though $ended is one"
    return 2
  fi
  for key in previous_session predecessor previous_work_session; do
    q=$(jq -rn --arg k "$key" --arg e "$ended" '{($k): $e} | tojson | @uri')
    if ! rows=$(boss-api GET "/api/jobs?kind=work-session&status=open&limit=50&metadata=$q" 2>/dev/null) || ! jq_doc_text "$rows" \
       || ! got=$(printf '%s' "$rows" | jq -c --arg k "$key" --arg e "$ended" '
            if (.data | type) == "array" and (.data | length) == .total
               and all(.data[]; .metadata[$k] == $e) then
              .data[] | {id, status, by: .metadata.opened_by,
                         at: (.metadata.last_active_at // .opened_at // ""),
                         prompts: .metadata.prompt_count}
            else error("short") end' 2>/dev/null); then
      continuation_unknown "$ended" "the open work-sessions naming it as $key were not read whole"
      return 2
    fi
    found="$found$got"$'\n'
  done
  pick=$(printf '%s' "$found" | jq -rs --arg e "$ended" --argjson owners "$owners" '
      map(select(.id != $e)) | unique_by(.id)
      | if any(.[]; (.by | type) != "string" or .by == "") then "unowned"
        else map(select(.status == "open" and (.by as $b | any($owners[]; . == $b))))
             | sort_by(.at) | last
             | if . == null then "none"
               else "\(.id) \(.prompts | if type == "number" and . >= 0 and . == floor then . else 0 end)"
               end
        end' 2>/dev/null)
  case "$pick" in
    none) return 1 ;;
    unowned)
      continuation_unknown "$ended" "a session naming it names no opened_by, so whose it is cannot be established"
      return 2 ;;
  esac
  next=${pick%% *}
  count=${pick#* }
  case "$next" in
    ????????-????-????-????-????????????) ;;
    *)
      continuation_unknown "$ended" "its continuations could not be judged"
      return 2 ;;
  esac
  case "${count:-empty}" in empty|*[!0-9]*) count=0 ;; esac
  if ! remember "$next" "$count"; then
    log "work-session $next continues $ended and could not be remembered — nothing adopted, nothing filed, the beat goes to $ended"
    return 2
  fi
  packet=$next
}

# The journal line for adopt_successor's answer 2: what could not be
# established about the ended packet `$1`'s continuation, and why (`$2`).
continuation_unknown() {
  log "whether work-session $1 already has an open continuation is not known — $2; nothing adopted, nothing filed, the beat goes to it"
}

# Files a work-session for this session through `boss job file` — the
# actor, the host, the cwd, the instant, Claude Code's session id and
# `$1`, the source word — remembers it under `dir` with the prompt count
# at 0, and sets `packet` to it. With `$2`, the packet it succeeds: the
# new one names it as `predecessor` and says so in its title. ONE filing
# for the two hooks that open a session (CLAUDE.md 9a): SessionStart,
# and a heartbeat that finds its packet ended under a live session
# (backlog 75c13c8f). Logs and returns 1 on any refusal; the caller
# decides what a session without a new packet does. A packet filed and
# not remembered is on the record all the same: logged, and the caller's
# to use now. A successor is found again by the next prompt, which
# adopts it; nothing files it twice.
file_session() {
  local source="$1" predecessor="${2:-}" host title out id
  actor_id
  if [ -z "$actor" ]; then
    log "nothing names the actor (BOSS_ACTOR or the actor file) — the door would refuse the write, so no packet is filed"
    return 1
  fi
  host=$(hostname 2>/dev/null || echo unknown)
  title="Session: $actor on $host"
  [ -z "$predecessor" ] || title="$title (successor of ${predecessor:0:8})"
  if ! jq -n \
    --arg actor "$actor" --arg host "$host" --arg cwd "$(field .cwd)" \
    --arg started_at "$(now_utc)" --arg session_id "$(field .session_id)" \
    --arg source "$source" --arg predecessor "$predecessor" \
    '{actor: $actor, host: $host, cwd: $cwd, started_at: $started_at,
      session_id: $session_id, source: $source, prompt_count: 0}
     + (if $predecessor == "" then {} else {predecessor: $predecessor} end)' \
    > "$dir/metadata.json" 2>/dev/null; then
    log "cannot write $dir/metadata.json"
    return 1
  fi
  if ! out=$(boss job file --kind work-session --title "$title" \
               --metadata "$dir/metadata.json" 2>&1); then
    log "boss job file refused: ${out##*$'\n'}"
    return 1
  fi
  # The verb's own confirmation line carries the id — copied, not retyped.
  id=$(printf '%s\n' "$out" | sed -n 's/^boss job: filed \([0-9a-f-]\{36\}\).*/\1/p')
  if [ -z "$id" ]; then
    log "boss job file answered without a packet id: ${out##*$'\n'}"
    return 1
  fi
  remember "$id" 0 \
    || log "work-session $id is filed and not remembered by session $(field .session_id)"
  packet=$id
}
