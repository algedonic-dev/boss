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
# did before a successor existed, and is read again here too: the holder
# this hook waited for may have moved the session.
#
# AND THE COUNT IS THE HOLDER'S ALONE (review 1099f09f, 2026-11-29). A
# hook that gave up the wait went on to read, raise and save the counter
# the holder was saving, and both sent 42 and retained 42: a rename is
# whole, but the read before it belonged to nobody. The lock is held
# from that read until the counted beat has answered, so every count
# sent is one more than the last one saved. A prompt without the lock
# beats the instant alone and counts nothing, now or later: prompt_count
# is the prompts this session counted under its lock, which can stand
# below the prompts submitted; no two of its prompts send the same one.
judged=""
locked=""
if session_lock; then
  locked=1
  session_packet
  [ -n "$packet" ] || bail "no work-session for session $(field .session_id) — SessionStart filed none"
  if command -v boss-api >/dev/null 2>&1 \
     && job=$(boss-api GET "/api/jobs/$packet" 2>/dev/null) \
     && jq_doc_text "$job" \
     && printf '%s' "$job" | jq -e '(.steps | type) == "array" and (.steps | length) > 0' >/dev/null 2>&1; then
    judged=$packet
    if ! (jq_doc_text "$job" && printf '%s' "$job" | jq -e 'any(.steps[]; .spec_slug == "active" and (.status == "ready" or .status == "active"))' >/dev/null 2>&1); then
      ended=$packet
      # A continuation already open is adopted before one is filed
      # (backlog 1dee1804; adopt_successor, lib.sh): a second successor
      # beside it would leave the continuation to age out unheard. So a
      # successor is filed only on a CONFIRMED none (1); a lookup that
      # could not say (2) files nothing and the beat goes to the ended
      # packet, as before a successor existed (review b138eb0e).
      adopt_successor "$ended" "$job"
      case $? in
        0) how="adopted its open continuation" ;;
        1)
          if file_session successor "$ended"; then
            how="successor opened"
          else
            how=""
            log "work-session $ended has ended and no successor could be filed — the beat goes to it"
          fi ;;
        *) how="" ;;
      esac
      if [ -n "$how" ]; then
        log "work-session $ended had ended under a live session — $how $packet"
        jq -n --arg s "$packet" '{successor: $s}' > "$dir/successor.json" 2>/dev/null \
          && boss job patch "$ended" "$dir/successor.json" >/dev/null 2>&1 \
          || log "the successor pointer on $ended was not written"
      fi
    fi
  else
    log "work-session $packet could not be read — not judged, the beat goes to it"
  fi
else
  session_packet
  [ -n "$packet" ] || bail "session $(field .session_id) ended while this prompt waited for its lock"
  log "work-session $packet is not judged without the session's lock — the beat goes to it and counts nothing"
fi
# THE COUNT IS SENT ONLY UNDER THE LOCK, AND ONLY WHEN IT IS THIS
# PACKET'S AND SAVED (review dfb11dd6): the one saved for it, else the
# one the record just read holds, plus this prompt. With neither, or when
# the new count could not be saved, the beat carries the instant alone —
# a wrong count lowers the record's.
count=""
[ -z "$locked" ] || session_count
if [ -z "$count" ] && [ "$packet" = "$judged" ]; then
  count=$(printf '%s' "$job" | jq -r '.metadata.prompt_count // 0
    | if type == "number" and . >= 0 and . == floor then . else empty end' 2>/dev/null || true)
  case "${count:-empty}" in empty|*[!0-9]*) count="" ;; esac
fi
n=""
if [ -n "$count" ] && save_state prompts "$packet $((count + 1))"; then
  n=$((count + 1))
fi
# The payload is this invocation's own file (review 1099f09f): one name
# for every prompt let an uncounted beat replace what the holder's patch
# was about to read.
beat=$(mktemp "$dir/heartbeat.XXXXXX" 2>/dev/null) || bail "cannot write a heartbeat under $dir"
trap 'rm -f "$beat"' EXIT
jq -n --arg at "$(now_utc)" --arg n "$n" \
  '{last_active_at: $at} + (if $n == "" then {} else {prompt_count: ($n | tonumber)} end)' \
  > "$beat" 2>/dev/null \
  || bail "cannot write $beat"
n=${n:-"(no count)"}
if out=$(boss job patch "$packet" "$beat" 2>&1); then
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
