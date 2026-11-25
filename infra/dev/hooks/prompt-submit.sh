#!/usr/bin/env bash
# UserPromptSubmit → the heartbeat (design 511fa7d4 car 2b, backlog
# da925366): `last_active_at` and `prompt_count` merged onto the
# work-session packet through `boss job patch`. NEVER the prompt text —
# `.prompt` is not read here at all: the session's existence and rhythm
# are the record; what was said is the transcript's. The clock rule
# `work-session-ends-when-silent` reads `last_active_at` as movement.
#
# THEN THE WORKING WINDOW (backlog 37e3295c). On this event stdout is
# added to the model's context, so the ONE line printed is the window
# `boss session window` reads off this session's packet: open-ended, an
# `until` instant, ended, or closed. Twice in two days a session ended
# on an hour said in chat with urgent work ready; the end it honours now
# comes from the record, every prompt, and an extension is a write to
# the packet. A failed read prints nothing — never a guessed window.
# Exit 0 always; see lib.sh.
. "$(dirname "$(readlink -f "$0")")/lib.sh"
read_payload
session_dir
session_packet
[ -n "$packet" ] || bail "no work-session for session $(field .session_id) — SessionStart filed none"
need_boss
# A LIVE SESSION ON AN ENDED PACKET (backlog 75c13c8f). The clock rule
# `work-session-ends-when-silent` ends a session six hours after its
# last heartbeat, and that is a true reading of silence — but a silent
# session is not a dead one: a Claude Code session left at its prompt
# overnight comes back. Measured 2026-11-17: 48c007cc was ended at
# 14:02Z after 6.9 h without a prompt, and from 14:45Z its own session
# wrote 18 heartbeats onto the closed packet while every reader saw a
# session that had ended — orders were sent to it, and a live peer was
# judged down; 19d78f83 the same from 01:06Z. A closed packet is never
# reopened, so the heartbeat that finds the packet's `active` step no
# longer open files a SUCCESSOR, points the old packet at it, and beats
# there: a session that speaks is open from that prompt on, and the old
# packet keeps the silence it truly had. An answer that cannot be read
# judges nothing — the beat goes where it always went.
#
# ONE HOOK AT A TIME (review of car 8e841219, run 0789f632). Two prompts
# of one session that both read the ended packet each filed a successor,
# and only one was remembered. So the judgement runs under the session's
# own lock (session_lock, lib.sh), and the packet is read AGAIN once the
# lock is held: a hook that waited reads the successor the first one
# filed, finds it open, and beats it. Without the lock nothing is filed
# — the beat goes to the packet the session remembers, unjudged, as it
# did before a successor existed.
if session_lock; then
  session_packet
  [ -n "$packet" ] || bail "no work-session for session $(field .session_id) — SessionStart filed none"
  if command -v boss-api >/dev/null 2>&1 \
     && job=$(boss-api GET "/api/jobs/$packet" 2>/dev/null) \
     && jq_doc_text "$job" \
     && printf '%s' "$job" | jq -e '(.steps | type) == "array" and (.steps | length) > 0' >/dev/null 2>&1; then
    if ! (jq_doc_text "$job" && printf '%s' "$job" | jq -e 'any(.steps[]; .spec_slug == "active" and (.status == "ready" or .status == "active"))' >/dev/null 2>&1); then
      ended=$packet
      if file_session successor "$ended"; then
        log "work-session $ended had ended under a live session — successor $packet opened"
        jq -n --arg s "$packet" '{successor: $s}' > "$dir/successor.json" 2>/dev/null \
          && boss job patch "$ended" "$dir/successor.json" >/dev/null 2>&1 \
          || log "the successor pointer on $ended was not written"
      else
        log "work-session $ended has ended and no successor could be filed — the beat goes to it"
      fi
    fi
  else
    log "work-session $packet could not be read — not judged, the beat goes to it"
  fi
else
  log "work-session $packet is not judged without the session's lock — the beat goes to it"
fi
n=$(tr -d '[:space:]' < "$dir/prompts" 2>/dev/null || true)
case "${n:-empty}" in empty|*[!0-9]*) n=0 ;; esac
n=$((n + 1))
printf '%s\n' "$n" > "$dir/prompts"
jq -n --arg at "$(now_utc)" --argjson n "$n" \
  '{last_active_at: $at, prompt_count: $n}' > "$dir/heartbeat.json" 2>/dev/null \
  || bail "cannot write $dir/heartbeat.json"
if out=$(boss job patch "$packet" "$dir/heartbeat.json" 2>&1); then
  log "heartbeat $n on work-session $packet"
else
  log "heartbeat $n on $packet refused: ${out##*$'\n'}"
fi
# The verb's own line, and only when it answered as itself.
if window=$(boss session window "$packet" 2>/dev/null); then
  window=$(printf '%s\n' "$window" | sed -n '1{/^work-session /p}')
  [ -n "$window" ] && printf '%s\n' "$window"
else
  log "the window of $packet could not be read — nothing printed"
fi
exit 0
