# Sourced by factory-loop.sh. The active factory-seat-alarm protocol
# declares the threshold and where the notice lands (1bbbd7c5). The loop
# observes real CLI turns. Pull passes and elapsed backoff are not turns.

# shellcheck source=infra/lib/jq.sh
. "$here/../lib/jq.sh"

seat_alarm_list() {
  local filter body
  filter=$(jq -rn --arg seat "$seat_name" --arg actor "$actor" \
    '{seat:$seat, actor:$actor} | tojson | @uri') || return 1
  body=$(boss-api GET "/api/jobs?kind=factory-seat-alarm&status=open&limit=10&metadata=$filter") || return 1
  jq_doc_text "$body" || return 1
  jq -ce --arg seat "$seat_name" --arg actor "$actor" '
    select((.data | type) == "array" and .total == (.data | length) and .total <= 2
      and (.data | unique_by(.subject.id) | length) == .total
      and all(.data[]; .metadata.cause as $cause
        | .kind == "factory-seat-alarm" and .status == "open"
          and .metadata.seat == $seat and .metadata.actor == $actor
          and ($cause == "turn-failure" or $cause == "model-limit")
          and .subject.id == ($seat + ":" + $actor + ":" + $cause)
          and (.id | type) == "string"))
    | .data' <<<"$body"
}

# Only copy keys and timestamps from the order record. A handoff is the
# last evidence from the seat. Newer orders have no later handoff in
# this read, which does not prove that the model never saw them.
seat_alarm_orders() {
  local session=$1 sid body
  sid=$(open_session) && [ -n "$sid" ] || return 1
  body=$(boss-api GET "/api/jobs/$sid") || return 1
  jq_doc_text "$body" || return 1
  jq -ce --arg id "$sid" --arg actor "$actor" '
    def stamp:
      (strings | select(length <= 40 and
        test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\.[0-9]+)?(Z|\\+00:00)$"))) // null;
    def utc:
      if type == "string" then sub("\\+00:00$"; "Z") | sub("\\.[0-9]+Z$"; "Z") else "" end;
    def key_stamp:
      capture("_(?<y>[0-9]{4})(?<m>[0-9]{2})(?<d>[0-9]{2})T(?<h>[0-9]{2})(?<min>[0-9]{2})(?<s>[0-9]{2})?Z$")
      | "\(.y)-\(.m)-\(.d)T\(.h):\(.min):\(.s // "00")Z";
    select(.id == $id and .kind == "work-session" and .metadata.actor == $actor)
    | .metadata as $m
    | ($m.handoff.at | stamp) as $ack
    | ($ack | utc) as $handoff
    | [$m | to_entries[] | select(.key == "order"
        or (.key | test("^(conductor_order_add|coordinator_order_add|david_order)_[0-9]{8}T[0-9]{4}([0-9]{2})?Z$")))
      | select((.value | type) == "object")
      | {key:.key, at:(if .key == "order" then .value.at | stamp else .key | key_stamp end)}
      | select($handoff == "" or (.at | utc) == "" or (.at | utc) >= $handoff)] as $orders
    | {session:$id, handoff_at:$ack,
       total:($orders | length), orders:($orders | sort_by(.at, .key) | reverse | .[:20])}' <<<"$body"
}

seat_alarm_work() {
  local queue
  queue=$(boss-api GET '/api/jobs/assignments?for=me&held=own&limit=20') || return 1
  jq_doc_text "$queue" || return 1
  jq -ce --arg actor "$actor" '
    select(.for.held == "own" and (.for.ids | index($actor)) != null
      and (.data | type) == "array" and (.total | type) == "number")
    | {total, work:[.data[:20][] | {job_id, step_id:.step.id,
          step:(.step.spec_slug // "" | .[:100]), status:.step.status}]}' <<<"$queue"
}

seat_alarm_role() {
  local agents
  agents=$(boss-api GET /api/agents) || return 1
  jq_doc_text "$agents" || return 1
  jq -ce --arg actor "$actor" '
    [.data[] | select(.id == $actor or (.aliases | index($actor)) != null)]
    | select(length == 1) | .[0]
    | {role:(.role | if type == "string" then .[:80] else null end),
       stations:[.stations[:12][]? | strings | .[:128]]}' <<<"$agents"
}

seat_alarm_notice() {
  local id=$1 subject=$2 packet step
  packet=$(boss-api GET "/api/jobs/$id") || return 1
  jq_doc_text "$packet" || return 1
  step=$(jq -er --arg id "$id" --arg subject "$subject" '
    select(.id == $id and .kind == "factory-seat-alarm" and .subject.id == $subject
      and .status == "open" and (.owner_id | type) == "string" and (.owner_id | length) > 0)
    | .steps[] | select(.spec_slug == "notice" and .assignee_id == null
      and .metadata.notify_on_done == true)
    | if .status == "completed" then "done" elif .status == "ready" then .id else empty end
  ' <<<"$packet") || return 1
  [ "$step" != done ] || return 0
  printf '%s\n' '{"status":"completed"}' >"$log.alarm-step.json" &&
    boss-api PUT "/api/jobs/$id/steps/$step" "$log.alarm-step.json" >/dev/null &&
    packet=$(boss-api GET "/api/jobs/$id") &&
    jq_doc_text "$packet" &&
    jq -e --arg id "$id" --arg step "$step" '
      .id == $id and any(.steps[]; .id == $step and .status == "completed")
    ' <<<"$packet" >/dev/null
}

seat_alarm_open() {
  local rows=$1 cause=$2 reason=$3 code=$4 reset_at=$5
  local subject orders work role answer id
  subject="$seat_name:$actor:$cause"
  # The read lets an existing packet finish filing its notice after an
  # interruption. The protocol's fence still decides a concurrent filing.
  id=$(jq -r --arg subject "$subject" '.[] | select(.subject.id == $subject) | .id' <<<"$rows") || return 1
  if [ -n "$id" ]; then
    seat_alarm_notice "$id" "$subject"
    return $?
  fi
  orders=$(seat_alarm_orders "$seat_alarm_session") || orders=null
  work=$(seat_alarm_work) || work=null
  role=$(seat_alarm_role) || role=null
  jq -n --arg seat "$seat_name" --arg actor "$actor" --arg cause "$cause" \
    --arg subject "$subject" --arg reason "$reason" \
    --arg reset "$reset_at" --argjson code "$code" --argjson turn "$turn" \
    --argjson failures "$seat_alarm_failures" --argjson orders "$orders" \
    --argjson work "$work" --argjson role "$role" '
    {kind:"factory-seat-alarm", status:"open", priority:"critical", tags:[],
     title:("Factory seat " + $seat + " needs attention: " + $reason),
     subject:{subject_kind:"custom",id:$subject},owner_id:"",
     metadata:{seat:$seat,actor:$actor,cause:$cause,reason:$reason,exit_code:$code,
       turn:$turn,failed_turns:$failures, reset_at:(if $reset == "" then null else $reset end),
       role:$role.role,stations:$role.stations,work_session:$orders.session,
       last_handoff_at:$orders.handoff_at,unacknowledged_order_count:$orders.total,
       unacknowledged_orders:$orders.orders,waiting_work_count:$work.total,waiting_work:$work.work}}
  ' >"$log.alarm.json" || return 1
  if ! answer=$(boss-api POST '/api/jobs?if_no_open_subject=true' "$log.alarm.json"); then
    if jq_doc_text "$answer" && jq -e --arg subject "$subject" '
          .code == "open-subject-occupied" and .subject == $subject
        ' <<<"$answer" >/dev/null 2>&1; then
      return 0
    fi
    say "seat alarm admission failed for $subject: ${answer:0:600}"
    return 1
  fi
  jq_doc_text "$answer" || return 1
  id=$(jq -er '.id | strings | select(length > 0)' <<<"$answer") || return 1
  if ! jq -e '.admission == "if-no-open-subject"' <<<"$answer" >/dev/null ||
     ! seat_alarm_notice "$id" "$subject"; then
    say "seat alarm $id was returned by admission but its fenced filing and notice could not be confirmed"
    return 1
  fi
  say "seat alarm $id filed for $subject; the notice step was recorded"
}

seat_alarm_recover() {
  local rows=$1 id subject packet step result=0
  printf '%s\n' '{"status":"completed"}' >"$log.alarm-recovery.json" || return 1
  while IFS=$'\t' read -r id subject; do
    if ! packet=$(boss-api GET "/api/jobs/$id") || ! jq_doc_text "$packet"; then
      result=1
      continue
    fi
    if jq -e --arg id "$id" '.id == $id and .status == "closed"' <<<"$packet" >/dev/null; then
      continue
    fi
    if ! seat_alarm_notice "$id" "$subject" ||
       ! packet=$(boss-api GET "/api/jobs/$id") || ! jq_doc_text "$packet"; then
      say "seat alarm $id still owes its notice before recovery can be recorded"
      result=1
      continue
    fi
    if step=$(jq -er --arg id "$id" --arg seat "$seat_name" --arg actor "$actor" '
         select(.id == $id and .kind == "factory-seat-alarm" and .status == "open"
           and .metadata.seat == $seat and .metadata.actor == $actor)
         | .steps[] | select(.spec_slug == "recover" and .status == "ready"
           and .assignee_id == null) | .id' <<<"$packet") &&
       boss-api PUT "/api/jobs/$id/steps/$step" "$log.alarm-recovery.json" >/dev/null &&
       packet=$(boss-api GET "/api/jobs/$id") &&
       jq_doc_text "$packet" &&
       jq -e --arg id "$id" '.id == $id and .status == "closed" and .metadata.outcome == "recovered"' \
         <<<"$packet" >/dev/null; then
      say "seat alarm $id recovered after clean turn $turn"
    else
      say "seat alarm $id recovery was not confirmed after clean turn $turn"
      result=1
    fi
  done < <(jq -r '.[] | [.id,.subject.id] | @tsv' <<<"$rows")
  return "$result"
}

seat_alarm_observe() {
  local reason=$1 code=$2 reset_at=$3 policy settings threshold on_limit cause rows
  if [ -z "$reason" ]; then
    seat_alarm_failures=0
    # Check once on supervisor startup as well as after any failure:
    # a previous supervisor may have left an alarm open.
    [ "$seat_alarm_reconcile" = true ] || return 0
    if rows=$(seat_alarm_list) && seat_alarm_recover "$rows"; then
      seat_alarm_reconcile=false
    else
      say "seat alarm recovery could not be reconciled for $seat_name"
    fi
    return 0
  fi
  seat_alarm_reconcile=true
  seat_alarm_failures=$((seat_alarm_failures + 1))
  policy=$(boss-api GET /api/workflows/factory-seat-alarm 2>"$log.alarm-policy.err") || {
    # Code can arrive before the workflow is published. Only a missing
    # row is disabled. A denied or broken read is visible in the log.
    grep -qx 'HTTP:404' "$log.alarm-policy.err" ||
      say "seat alarm policy could not be read: $(<"$log.alarm-policy.err")"
    return 0
  }
  if ! jq_doc_text "$policy" || ! settings=$(jq -er '
        select(.kind == "factory-seat-alarm" and .status == "active" and .metadata.open_per_subject == "one")
        | select(.metadata.owner_role | strings | test("^[a-z][a-z0-9-]{0,63}$"))
        | .metadata.alarm as $a
        | select(($a.consecutive_failures | type) == "number"
          and ($a.consecutive_failures | floor) == $a.consecutive_failures
          and $a.consecutive_failures >= 1 and $a.consecutive_failures <= 1000
          and ($a.on_limit | type) == "boolean")
        | [$a.consecutive_failures, $a.on_limit] | @tsv' <<<"$policy"); then
    say "seat alarm policy is invalid: check the active workflow threshold and owner role"
    return 0
  fi
  read -r threshold on_limit <<<"$settings"
  cause=turn-failure
  [ "$reason" != 'model rate or capacity limit' ] || cause=model-limit
  if [ "$seat_alarm_failures" -ge "$threshold" ] ||
     { [ "$cause" = model-limit ] && [ "$on_limit" = true ]; }; then
    if ! rows=$(seat_alarm_list) || ! seat_alarm_open "$rows" "$cause" "$reason" "$code" "$reset_at"; then
      say "seat alarm for $seat_name ($cause) could not be reconciled"
    fi
  fi
}
