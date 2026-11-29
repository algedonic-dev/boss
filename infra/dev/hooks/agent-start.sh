#!/usr/bin/env bash
# PreToolUse on the Agent tool → `boss dispatch <session> --from-hook`
# (design 511fa7d4 car 2b, backlog da925366). The payload is piped to
# the verb verbatim; the verb reads the prompt, dispatches the packet
# it names (the prompt as the brief, the session on the run), links a
# run it already carries, or counts an untracked run — and never
# refuses (crates/orchestrators/boss-cli/src/dispatch_hook.rs).
#
# Two things come back. The verb's STDOUT is the hook's answer — the
# updatedInput JSON that puts the run section on the agent's prompt
# when a packet was dispatched, a deny when it stops the call, empty
# otherwise — and it is THIS script's stdout, never captured: a
# dispatch refused after its claim writes its deny and only then
# releases the step (design 11b9d856), and a deny held in `$(…)` until
# the verb had exited reached the harness after that release, or never
# if this script was stopped first (review cbe998fe of car 97fac683).
# BOSS_HOOK_ANSWER_IS_HOOK_STDOUT=1 says so to the verb, which releases
# nothing without it. The verb's STDERR carries one `agent_run=<id>`
# line, stored under the call's tool_use_id so agent-stop.sh can report
# the run when the agent returns; every other stderr line goes to the
# journal. Exit 0 always; see lib.sh.
. "$(dirname "$(readlink -f "$0")")/lib.sh"
read_payload
[ "$(field .tool_name)" = Agent ] || exit 0
session_dir
session_packet
need_boss
mkdir -p "$dir/runs" 2>/dev/null || bail "cannot create $dir/runs"
# The definitions THIS session loaded (backlog e1c4dc93), written by
# session-start.sh: the door refuses a dispatch whose effort selects one
# this session cannot load, rather than letting the Agent call fail
# after the claim and the run are filed.
export BOSS_SESSION_AGENT_DEFINITIONS="$dir/definitions"
err="$dir/dispatch.$$.err"
printf '%s' "$payload" | BOSS_HOOK_ANSWER_IS_HOOK_STDOUT=1 boss dispatch "${packet:--}" --from-hook 2>"$err"
status=$?
run=$(sed -n 's/^agent_run=//p' "$err" | tr -d '[:space:]')
while IFS= read -r line; do
  case "$line" in agent_run=*|'') ;; *) log "$line" ;; esac
done < "$err"
rm -f "$err"
[ "$status" -eq 0 ] || log "boss dispatch --from-hook exited $status — the Agent call proceeds unrecorded"
tool_use=$(field .tool_use_id)
if [ -n "$run" ] && [ -n "$tool_use" ]; then
  case "$tool_use" in */*|.|..) log "tool_use_id $tool_use is not a filename — run $run not remembered" ;;
    *) printf '%s\n' "$run" > "$dir/runs/$tool_use" ;;
  esac
fi
exit 0
