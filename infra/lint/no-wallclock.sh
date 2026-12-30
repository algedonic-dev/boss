#!/usr/bin/env bash
# Forbid chrono::Utc::now() outside the allowlist of crates that
# legitimately need wall-clock access. Matches `Utc::now` on a word
# boundary, so it catches the called forms `chrono::Utc::now()` /
# bare `Utc::now()` AND the function-reference form
# `unwrap_or_else(Utc::now)` — the latter leaks identically (it gets
# invoked with no args later) and previously slipped past a
# parens-requiring regex into a projection rebuilder.
#
# Why this exists — updated for the sim-stamp retirement (David,
# 2026-08-22, packet a7a4cae5). Three rules now share this gate:
#
#   1. RECORD STAMPS ARE WALL TIME, minted centrally. `EventStamp`
#      (crates/core/boss-core/src/publisher.rs) and
#      `boss_clock_client::wall_now()` are the only sanctioned
#      sources of an `Event.timestamp` / `audit_log.timestamp`.
#      Handlers do not mint their own second wall reading — the row
#      bind and the record must share ONE instant (`stamp.timestamp`)
#      or replay-diff reproduces a different row than the live write.
#   2. BUSINESS DATES ROUTE THROUGH THE CLOCK PORT. "What day is it
#      in this company's timeline" (`happened_on`, `issued_on`,
#      `completed_on` defaults, aging buckets, `{day}` tokens) still
#      reads `state.clock.now().await.now` — sim-aware by design.
#      A stray Utc::now() in domain-date logic desyncs the demo's
#      business timeline the same way it always did (the class that
#      surfaced 116k mis-dated rows in regen 18, closed by v1.0.5
#      #68). This lint keeps that leak class from recurring.
#   3. A DISPATCHER HANDLER STAMPS ITS FIRING, NOT ITS CLOCK (backlog
#      2b03a2df). In the handlers crate even the sanctioned
#      `wall_now()` / `now_from()` are refused outside a short
#      allowlist: what a handler writes is about the event, tick or
#      day that fired it. The third pass, "Dispatcher-handler clock
#      pass", below.
#   4. A WINDOW IS NOT CUT FROM THE WALL CLOCK (backlog 5fb858ea).
#      `wall_now()` is sanctioned as a STAMP, so the Rust pass lets it
#      through anywhere — including `wall_now() - Duration::hours(h)`,
#      which is a window, not a stamp. The fourth pass, "Wall-clock
#      window pass", below.
#
# Allowlist: only these paths may call Utc::now()
#   * crates/core/boss-clock/         (the clock-api itself —
#                                      wall-mode IS Utc::now())
#   * crates/core/boss-clock-client/  (WallClockClient, the transport-
#                                      error fallback, and `wall_now()`
#                                      — THE sanctioned record-stamp
#                                      source outside EventStamp)
#   * crates/core/boss-core/src/publisher.rs
#                                     (EventStamp mints the record
#                                      stamp — wall by decision)
#   * **/tests/                       (test files; no production
#                                      runtime)
#   * a whole-file test module        (`#[cfg(test)] mod tests;` in the
#                                      parent, the tests in tests.rs —
#                                      lib/test-file.sh, the predicate
#                                      no-employee-id-literal shares;
#                                      backlog e9c77544. Until 2026-09-18
#                                      only the inline shape below was
#                                      read, so a builder kept 4,651
#                                      lines' tests inline to stay green)
#   * #[cfg(test)] items              (inline test blocks — the
#                                      exemption is the attributed
#                                      item's BODY, brace-counted; it
#                                      used to run to end-of-file and
#                                      swallowed three production
#                                      callsites, see
#                                      `in_cfg_test_item` below)
#   * cli boundary tools (e.g. boss-cli emit) — call with the path
#     argument to the lint when extending
#
# Usage:
#   ./infra/lint/no-wallclock.sh              # scan the tree
#   ./infra/lint/no-wallclock.sh --self-test  # pin the cfg(test) rule
#
# Exit 0 = clean, 1 = violations.
#
# Wire into CI by adding to the PR-time check matrix.

set -euo pipefail

LINT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$LINT_DIR/../.."
# shellcheck source=infra/lint/lib/scanned.sh
. "$LINT_DIR/lib/scanned.sh" || exit 3
# shellcheck source=infra/lint/lib/allowlist.sh
. "$LINT_DIR/lib/allowlist.sh" || exit 3
# shellcheck source=infra/lint/lib/test-file.sh
. "$LINT_DIR/lib/test-file.sh" || exit 3
# shellcheck source=infra/lint/lib/policy-insert-wallclock.sh
. "$LINT_DIR/lib/policy-insert-wallclock.sh" || exit 3

LINT=no-wallclock

# Path-prefix patterns that are allowed.
#
# Adding to this list: the bar is "this path's Utc::now() never
# stamps an audit_log row." Authentication tokens, internal queue
# claim timestamps, runtime dispatcher cost-window math,
# diagnostic checkpoints — none of those route through the
# Event::new + DomainPublisher pipeline that lands in audit_log,
# so wallclock there is correct.
#
# When in doubt, leave it OUT and audit the callsite. The cost
# of a false-positive flag is a 30-second look; the cost of a
# silent wallclock leak is a regen 18 (116k mis-dated rows).
#
# And when a callsite is gone, take its entry OUT in the same change.
# Both lists are held to lib/allowlist.sh's two rules — every entry
# names a path that exists, and every entry excused at least one
# production callsite this run. On 2026-09-18 (backlog cdf2d959,
# audit §4) the two lists held 47 entries: 4 named files that no
# longer existed, 9 named files with no production Utc::now() left
# in them, and 9 named port.rs / in_memory.rs files the convention
# rules in is_allowed() already excuse before the lists are
# consulted. 22 allowances excusing nothing, each a hole the next
# leak in that file would have walked through; 25 remain.
ALLOWED_PREFIXES=(
  # The clock-api itself, the wall-mode path that IS Utc::now()
  "crates/core/boss-clock/"
  # WallClockClient + ReqwestClockClient's transport-error fallback +
  # wall_now(), the sanctioned record-stamp source.
  "crates/core/boss-clock-client/"
  # EventStamp mints the record stamp — wall-clock by decision
  # (sim time retired from the record, David 2026-08-22, packet
  # a7a4cae5). The one place Event timestamps are born for live
  # emits.
  "crates/core/boss-core/src/publisher.rs"
  # Auth tokens — wallclock IS the right semantic for token
  # freshness checks (jwt-style "now > exp"). Doesn't emit
  # audit_log; manages local in-process auth state only.
  "crates/core/boss-gateway/src/local_auth.rs"
  # Perf metrics — diagnostic only, never emitted as audit
  "crates/core/boss-gateway/src/perf.rs"
  # The machine gate's miss tally (design 6805c764): first/last-seen
  # on an in-process, bounded count of tokenless callers, answered on
  # /api/machine-gate/misses and lost on restart. Telemetry, never an
  # audit_log row — and the gate runs in every service, including the
  # clock's own, so it cannot wait on the clock port to say when.
  "crates/core/boss-core/src/machine_gate.rs"
  # The policy check's refusal tally (F7 of backlog b8e75382): the same
  # shape as the machine gate's beside it — when it began and when each
  # key was first and last seen, in process, bounded, answered on
  # /api/policy/check/refusals and lost on restart. Telemetry the enforce
  # flip's clean window and the lapsed-grant alarm read, never an
  # audit_log row.
  "crates/core/boss-policy/src/check_mode.rs"
  # The actor-role report's tally (design abf9eeae; backlog e0bdba74):
  # the third of that shape — when it began, when each shape was first
  # and last seen, and the instant its 72-hour window is read at, in
  # process and bounded, answered on each service's
  # /actor-role-reports. It runs in every service, the clock's own
  # included, so it cannot wait on the clock port to say when. The
  # facts it states are stamped by EventStamp like every record; the
  # `since` they carry is the tally's own start, a payload field.
  "crates/core/boss-policy-client/src/role_reporting.rs"
  # Diagnostic CLI — checkpoint timestamps in operator output.
  "crates/core/boss-events/src/bin/boss_audit_integrity_check.rs"
  # Deprecated clock helpers, pre-Clock-as-service. The module
  # itself still exists for backward compat but new code should
  # use boss_clock_client::ClockClient.
  "crates/core/boss-core/src/clock.rs"
  # Policy rule-engine evaluator: rule expiry math is local
  # decision logic, not audit-emitting. Post-#84 the engine
  # lives in boss-policy-client. (port.rs and in_memory.rs files
  # are excused by the convention rules in is_allowed() and are
  # not listed here — an entry the convention shadows is never
  # used, and the used-check refuses it.)
  "crates/core/boss-policy-client/src/engine.rs"
  # ML inference: predictions land in the ml_predictions table,
  # not audit_log. created_at / updated_at on those rows is
  # wallclock by design.
  "crates/core/boss-ml/"
  # CLI flag defaults (today = Utc::now().date_naive() unless
  # --today is passed). Operators override at runtime.
  "crates/modules/boss-ledger/src/bin/boss_ledger_recognize.rs"
  # Sim output: shape_driven engine wires sim-time anchors via
  # clock-api in the LiveApiOutput path (#72). The shape_driven
  # / output.rs core uses Utc::now() in test/in-memory paths
  # only; LiveApiOutput goes through advance_clock_to_instant.
  "crates/orchestrators/boss-sim/src/output.rs"
  # boss-jobs registry + step-plugin row creation timestamps
  # (created_at on WorkflowSpec, StepPluginSpec rows). These
  # are reference-data rows in the platform registry — not
  # audit-emitting sim/operations work.
  "crates/core/boss-jobs/src/registry.rs"
  "crates/core/boss-jobs/src/step_plugins.rs"
  # Scheduling fallbacks: HTTP handlers use Utc::now() as the
  # default when ?from query param is absent (operator viewing
  # the calendar wants "now-ish"). Materialize daemon uses it
  # for the next-week computation.
  "crates/core/boss-jobs/src/scheduling/materialize.rs"
  "crates/core/boss-jobs/src/scheduling/http.rs"
)

# Files whose entire body is exempt (e.g. CLI boundary tools
# where wallclock is the intent; the boss-cli emit subcommand
# constructs an Event for stdout inspection — never published —
# and the operator's wallclock IS the intended timestamp).
ALLOWED_FILES=(
  "crates/orchestrators/boss-cli/src/main.rs"
  # The train conductor, same class as its two siblings above and
  # adjudicated on the heuristic repair that first made it visible
  # (packet 5cccfbee, 2026-08-23). It stamps `completed_at` into a
  # step's metadata payload because a step carries only a completion
  # DATE and the arrival report's timings are real durations of real
  # CI runs. Wall is the only reading that means anything there: a
  # conductor run is IT-department work in the real world, not a date
  # in the brewery's simulated calendar, and the Job it writes to is
  # non-simulated. Rule 1 is untouched — this is a payload field, and
  # the record stamp is still minted by EventStamp.
  "crates/orchestrators/boss-cli/src/train/conductor.rs"
  # The sim binary's `went_live=` marker on the regenerate-deployment
  # backfill step: when did this regen actually go live, in real time.
  # Deployment bookkeeping on a real Job, not a brewery business date
  # — the same reason this file is already allowed by the SQL pass
  # below. Surfaced by the same heuristic repair; its mid-file
  # `mod day_cursor_tests` was what hid it.
  "crates/tenants/boss-brewery-engine/src/bin/boss_brewery_sim.rs"
  # File-references GC daemon: wallclock IS the right "now"
  # for deciding whether soft-deleted bytes are past their
  # retention window. Operator-time semantics.
  "crates/core/boss-content/src/bin/boss_files_gc.rs"
  # The factory observer pod's binary (backlog 7bfa8db1): the edge that
  # hands the observer program its injected clock and dates the list
  # alarm. What it judges is real-world liveness — is a seat pod's
  # launch still alive, has a whole list been read within a heartbeat —
  # never a date in a tenant's business timeline, so wall is the only
  # reading that means anything. The library takes the clock as an
  # argument and stays clean; the records it posts are stamped by the
  # jobs API, not here.
  "crates/core/boss-jobs/src/bin/boss_factory_observer.rs"
)

allowlist_paths_exist "$LINT" "${ALLOWED_PREFIXES[@]}" "${ALLOWED_FILES[@]}"
allow_used=""

is_allowed() {
  local file="$1"
  # Test files anywhere are fine — a tests/ path or a whole-file
  # cfg(test) module (lib/test-file.sh).
  if is_test_file "$file"; then
    return 0
  fi
  # In-memory adapters are by convention test fixtures (the prod
  # path uses the postgres adapter); the in_memory.rs naming
  # convention is consistent across the workspace. Allow these
  # crate-wide — if a non-test in-memory caller needs review,
  # demote individually.
  if [[ "$file" == *"/in_memory.rs" ]]; then
    return 0
  fi
  # Trait port.rs defaults are convenience overloads that
  # delegate to _at variants. New code should call _at directly;
  # the bare overloads exist for legacy callers + tests.
  if [[ "$file" == *"/port.rs" ]]; then
    return 0
  fi
  # Doc-comment lines that reference Utc::now() in prose (not code)
  # land in `///` blocks; we filter those out via the grep below
  # so they never reach this gate.
  for prefix in "${ALLOWED_PREFIXES[@]}"; do
    if [[ "$file" == "$prefix"* ]]; then
      allow_used="$allow_used"$'\n'"$prefix"
      return 0
    fi
  done
  for allowed in "${ALLOWED_FILES[@]}"; do
    if [[ "$file" == "$allowed" ]]; then
      allow_used="$allow_used"$'\n'"$allowed"
      return 0
    fi
  done
  return 1
}

# rg if available (much faster on large trees), grep -r as fallback.
if command -v rg >/dev/null 2>&1; then
  search() { rg -n --type rust 'Utc::now\b' crates/ "$@"; }
else
  search() {
    grep -rn --include='*.rs' -E 'Utc::now\b' crates/ "$@" || true
  }
fi

# Is FILE:LINE inside the body of a `#[cfg(test)]` item? Prints
# "test" or "prod".
#
# THE BUG THIS REPLACES (packet 5cccfbee). The old rule was "find the
# nearest preceding `#[cfg(test)]`; if there is one, the hit is test
# code." A `#[cfg(test)]` attribute applies to ONE item, but that rule
# never closed the region, so the first one in a file exempted every
# line after it — silently, with the lint still printing "clean".
# Three production callsites were swallowed that way, and none of them
# was in a test:
#
#   boss-cli/src/train.rs:465        #[cfg(test)] on a const fn
#                                    → hid line 2376, 1900 lines later
#   boss-cli/src/docs_flush.rs:790   #[cfg(test)] on a fn
#                                    → hid `today()` six lines later
#   boss_brewery_sim.rs:1226         a MID-FILE `mod day_cursor_tests`
#                                    → hid line 1563
#
# A lint whose exemption has no end is not an allowlist, it is a
# silence, and this one grew every time somebody added an inline test
# helper high in a file. All three are adjudicated below now — two as
# explicit ALLOWED_FILES entries with a reason, one already allowed —
# which is the mechanism the header promises.
#
# THE RULE NOW: the exemption is exactly the attributed item's body,
# found by counting braces from the item header to its match. Nothing
# outside a `#[cfg(test)]` item can be exempted by this pass, so a new
# leak anywhere else is loud on the run that introduces it. Bodiless
# items (`#[cfg(test)] use ...;`) end at their semicolon. Pinned by
# `--self-test`.
in_cfg_test_item() {
  awk -v target="$2" '
    function braces(s,   t, o, c) {
      t = s; o = gsub(/\{/, "", t)
      t = s; c = gsub(/\}/, "", t)
      return o - c
    }
    {
      seg = $0
      if (state == "" || state == "out") {
        if ($0 ~ /^[[:space:]]*#\[cfg\(test\)\]/) {
          state = "pending"
          # Anything trailing on the attribute line is the item start
          # (`#[cfg(test)] mod tests {` on one line).
          sub(/^[[:space:]]*#\[cfg\(test\)\]/, "", seg)
        } else {
          seg = ""
        }
      } else if (state == "pending") {
        # Stacked attributes, doc comments and blanks sit between the
        # attribute and the item it applies to.
        if ($0 ~ /^[[:space:]]*(#\[|\/\/|$)/) {
          seg = ""
        } else {
          state = "item"; depth = 0; opened = 0
        }
      }
      if (state == "pending" && seg ~ /[^[:space:]]/) {
        state = "item"; depth = 0; opened = 0
      }
      if (state == "item") {
        depth += braces(seg)
        if (seg ~ /\{/) { opened = 1 }
        if (opened && depth <= 0) { ending = 1 }
        else if (!opened && seg ~ /;[[:space:]]*$/) { ending = 1 }
        else { ending = 0 }
      }
      if (NR == target) { print (state == "item" ? "test" : "prod"); exit }
      if (state == "item" && ending) { state = "out"; ending = 0 }
    }
  ' "$1" 2>/dev/null || echo "prod"
}

# ============================================================
# Dispatcher-handler clock pass (backlog 2b03a2df)
# ============================================================
#
# A dispatcher handler acts on a FIRING — an event, a clock tick, a
# clock day — and what it writes is about that firing. So the instant it
# stamps or measures against is the firing's own: `ctx.firing_instant()`
# (the tick's `_at`, else the event's `timestamp`), `ctx.firing_day()`
# (a clock day's `_day`), or `ctx.firing_instant_or_day_start()` (a
# day-fired measurement, anchored at the midnight the day fell due). A
# clock read at the moment the dispatcher CONSUMED the firing makes the
# record say when it was read, and a redelivery or a replay says
# something different each time.
#
# The Rust pass above cannot see this. `wall_now()` and `now_from()` are
# the sanctioned spellings everywhere else, so the handlers that used them
# passed it clean: on 2026-09-28 four handlers stamped the consumer's
# clock onto what they filed — auto-park's car step `completed_at`, the
# cadence sweep's `silent_for_minutes`, the estate alarm's series ages
# and the retro opener's week (eabc5943 had fixed three others, and its
# `wall_now` fallback). This pass refuses either call in a handlers-crate
# production module, word-bounded so `now_from_foo` is not one.
#
# Allowlist: a real-time use that is correct, with its reason, one file
# per entry — held to lib/allowlist.sh's two rules like the lists above.
HANDLERS_SRC="crates/orchestrators/boss-dispatcher-handlers/src"
HANDLER_CLOCK_ALLOWED=(
  # A GitHub App JWT's `iat`/`exp` (`self.root.jwt(wall_now())`): GitHub
  # judges it against real time, and it is sent, never written to a
  # packet. Any instant but now is a token GitHub refuses.
  "$HANDLERS_SRC/handlers/credential_issuer.rs"
  # Two real-time uses, neither a packet stamp: `plan_refresh` compares an
  # installed token's expiry against the refresh window NOW (a rotation
  # judged at a replayed instant would keep a dead token), and a revoked
  # token's Secret gets a wall-time expiry key so every consumer reads it
  # as not-live from that moment.
  "$HANDLERS_SRC/handlers/credential_rotate_github_app.rs"
  # Two real-time uses, neither a packet stamp (design 6805c764, car 3):
  # the Secret's `promoted-at`, and the revoke's drain judgement, which
  # compares it and every gate's tally (`last_seen`, `started_at`, each
  # the gate process's own Utc::now) against NOW. A firing's instant is a
  # tick that may be replayed; judged at it, a caller seen after it would
  # read as outside the window and the old token would be revoked under
  # a caller still sending it.
  "$HANDLERS_SRC/handlers/credential_rotate_self_issued.rs"
  # Protected collector TLS observation: actual certificate/token expiry and
  # the fresh native invocation window. Private originals only, never a packet
  # or audit stamp. A replayed firing cannot prove the endpoint is serving NOW.
  "$HANDLERS_SRC/handlers/managed_collector_tls/observer/evidence.rs"
  # The source-only launch broker moved here from boss-cli (68e53553).
  # The private collection operation rejects a caller whose signed grant
  # has expired before or during the metadata reads.
  "$HANDLERS_SRC/launch_controller/managed_cache/collection.rs"
  # IPC admission checks the caller against the token's actual lifetime.
  "$HANDLERS_SRC/launch_controller/managed_cache/ipc.rs"
  # Scope resolution may finish after its caller's signed grant expires.
  "$HANDLERS_SRC/launch_controller/managed_cache/scope.rs"
  # The issuer checks real token expiry. The private cache records when
  # the actual provider refresh began and returned.
  "$HANDLERS_SRC/launch_controller/managed_cache/verification.rs"
  # A broker that restarted judges the same real expiry again before it makes
  # that issuer's proof again. A login that ran out since is refused. Neither
  # reading is written anywhere.
  "$HANDLERS_SRC/launch_controller/managed_cache/files/selection/recovery.rs"
)
handler_allow_used=""

is_handler_clock_allowed() {
  local file="$1" allowed
  for allowed in "${HANDLER_CLOCK_ALLOWED[@]}"; do
    if [[ "$file" == "$allowed" ]]; then
      handler_allow_used="$handler_allow_used"$'\n'"$allowed"
      return 0
    fi
  done
  return 1
}

# handler_clock_violations <src-root>: sets `handler_hits` to every
# production `wall_now` / `now_from` under <src-root> that no allowlist
# entry excuses, one `file:line:code` per element. Comment lines,
# whole-file test modules and `#[cfg(test)]` item bodies are not
# production. It sets globals rather than printing, because a
# `$(...)` capture runs it in a subshell and would lose the
# `handler_allow_used` record the stale-entry check reads.
handler_hits=()
handler_clock_violations() {
  local raw line file rest lineno code
  handler_hits=()
  raw=$(grep -rnE --include='*.rs' '\b(wall_now|now_from)\b' "$1" || true)
  while IFS= read -r line; do
    [ -z "$line" ] && continue
    file="${line%%:*}"
    rest="${line#*:}"
    lineno="${rest%%:*}"
    code="${rest#*:}"
    [[ "$code" =~ ^[[:space:]]*// ]] && continue
    is_test_file "$file" && continue
    [ "$(in_cfg_test_item "$file" "$lineno")" = "test" ] && continue
    is_handler_clock_allowed "$file" && continue
    handler_hits+=("$line")
  done <<<"$raw"
}

# ============================================================
# Wall-clock window pass (backlog 5fb858ea)
# ============================================================
#
# `wall_now()` is the sanctioned spelling of a record STAMP, which is why
# the Rust pass above lets it through anywhere. Arithmetic on it is never
# a stamp: `wall_now() - Duration::hours(h)` is the start of a WINDOW, and
# a window belongs to the injected clock (`now_from(&state.clock)`), where
# a frozen test clock and a SIM deployment can see it. On 2026-10-15
# `/api/yard/moves` cut its window that way while its tests froze the
# injected clock; once the real clock ran 24 h past the fixture
# (17:02:53Z) every gate that ran boss-jobs went red, 7 of 7 plus train
# 71a1e432, until #1190 moved it. The same expression still sat in the
# routes and regions reads of the same record.
#
# A HIT is a production `wall_now()` that is an operand of `+` or `-`,
# on either side, after any method chain (`wall_now().timestamp() + 60`),
# on its own line or with the operator leading the next one (rustfmt's
# wrap); or the receiver or argument of chrono's arithmetic methods
# (`checked_add_*`, `checked_sub_*`, `signed_duration_since`). A
# comparison (`expires_at <= wall_now().timestamp()`) is not arithmetic
# and is not a hit. It is a line pattern: `let t = wall_now();` then
# `t - d` escapes it, and so does `Utc::now() - d` in a file the Rust
# pass allows — say so when you reach for either.
#
# Allowlist: a real-time window that is correct, one file per entry, with
# its reason — held to lib/allowlist.sh's two rules like the lists above.
# The bar: the window is judged against the machine's own time and never
# against a record, a fixture, or anything a SIM clock dates (a token's
# expiry sent to a third party is the shape). Empty at introduction:
# every production hit then was the defect.
WALL_WINDOW_ALLOWED=()
wall_window_allow_used=""

is_wall_window_allowed() {
  local file="$1" allowed
  for allowed in "${WALL_WINDOW_ALLOWED[@]}"; do
    if [[ "$file" == "$allowed" ]]; then
      wall_window_allow_used="$wall_window_allow_used"$'\n'"$allowed"
      return 0
    fi
  done
  return 1
}

# wall_window_lines <file>: prints `file:line:code` for every line of
# <file> where `wall_now()` takes part in arithmetic (the HIT above),
# comment lines excluded. Whether the line is production is the caller's.
wall_window_lines() {
  awk -v f="$1" '
    function arith(s) {
      return s ~ /(^|[^A-Za-z0-9_])wall_now\(\)(\.[A-Za-z_]+\([^()]*\))*[[:space:]]*[-+]([^=>]|$)/ \
        || s ~ /[-+][[:space:]]*([A-Za-z_]+::)*wall_now\(\)/ \
        || s ~ /(^|[^A-Za-z0-9_])wall_now\(\)\.(checked_(add|sub)_[a-z]+|signed_duration_since)\(/ \
        || s ~ /(checked_(add|sub)_[a-z]+|signed_duration_since)\(([A-Za-z_]+::)*wall_now\(\)/
    }
    { line[NR] = $0 }
    END {
      for (i = 1; i <= NR; i++) {
        s = line[i]
        if (s ~ /^[[:space:]]*\/\//) continue
        if (s !~ /(^|[^A-Za-z0-9_])wall_now\(\)/) continue
        hit = arith(s)
        if (!hit && s ~ /wall_now\(\)(\.[A-Za-z_]+\([^()]*\))*[[:space:]]*$/ \
            && (i + 1) in line && line[i + 1] ~ /^[[:space:]]*[-+]([^=>]|$)/) hit = 1
        if (hit) print f ":" i ":" s
      }
    }' "$1"
}

# wall_window_violations <src-root>: sets `wall_window_hits` to every
# production hit under <src-root> no allowlist entry excuses, one
# `file:line:code` per element. Globals rather than printing, for the
# same subshell reason as handler_clock_violations.
wall_window_hits=()
wall_window_violations() {
  local files file raw line rest lineno
  wall_window_hits=()
  files=$(grep -rlE --include='*.rs' '\bwall_now\(\)' "$1" || true)
  while IFS= read -r file; do
    [ -z "$file" ] && continue
    is_test_file "$file" && continue
    raw=$(wall_window_lines "$file")
    while IFS= read -r line; do
      [ -z "$line" ] && continue
      rest="${line#*:}"
      lineno="${rest%%:*}"
      [ "$(in_cfg_test_item "$file" "$lineno")" = "test" ] && continue
      is_wall_window_allowed "$file" && continue
      wall_window_hits+=("$line")
    done <<<"$raw"
  done <<<"$files"
}

# --self-test: the classifier against a fixture carrying both shapes
# that used to swallow a file. Runs without touching the tree.
if [ "${1:-}" = "--self-test" ]; then
  fixture=$(mktemp -t no-wallclock-selftest.XXXXXX)
  trap 'rm -f "$fixture"' EXIT
  cat >"$fixture" <<'FIXTURE'
use chrono::Utc;

impl Policy {
    /// A test-only constructor. FUNCTION-level `#[cfg(test)]`, not a
    /// module — the item ends at its closing brace.
    #[cfg(test)]
    pub(crate) const fn immediate() -> Self {
        Policy
    }
}

fn production_leak() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
mod mid_file_tests {
    use super::*;
    #[test]
    fn t() {
        let _ = Utc::now();
    }
}

fn second_production_leak() -> String {
    Utc::now().to_rfc3339()
}
FIXTURE
  # line 13 production, line 21 inside the test mod, line 26 production
  # again — the case a never-closing exemption gets wrong.
  st_fail=0
  for probe in "13:prod" "21:test" "26:prod"; do
    ln="${probe%%:*}"; want="${probe##*:}"
    got=$(in_cfg_test_item "$fixture" "$ln")
    if [ "$got" != "$want" ]; then
      echo "self-test FAIL: line $ln classified '$got', expected '$want'"
      st_fail=1
    fi
  done
  # The whole-file shape, through is_allowed: `#[cfg(test)] mod tests;`
  # in the parent makes tests.rs a test file; a tests.rs no parent
  # declares under cfg(test) is production (backlog e9c77544).
  whole=$(mktemp -d -t no-wallclock-selftest.XXXXXX)
  trap 'rm -f "$fixture"; rm -rf "$whole"' EXIT
  mkdir -p "$whole/declared" "$whole/undeclared"
  printf '#[cfg(test)]\nmod tests;\n' >"$whole/declared/lib.rs"
  printf 'let _ = Utc::now();\n' >"$whole/declared/tests.rs"
  printf 'mod tests;\n' >"$whole/undeclared/lib.rs"
  printf 'let _ = Utc::now();\n' >"$whole/undeclared/tests.rs"
  if ! is_allowed "$whole/declared/tests.rs"; then
    echo "self-test FAIL: a tests.rs the parent declares under #[cfg(test)] classified as production"
    st_fail=1
  fi
  if is_allowed "$whole/undeclared/tests.rs"; then
    echo "self-test FAIL: a tests.rs no parent declares under #[cfg(test)] classified as a test file"
    st_fail=1
  fi
  # The handler pass (backlog 2b03a2df): a production `now_from` and
  # `wall_now` are named; the same calls in a comment, in a
  # `#[cfg(test)]` item, and a longer identifier are not.
  mkdir -p "$whole/handlers"
  printf '%s\n' \
    'async fn invoke(&self) {' \
    '    let now = boss_clock_client::now_from(&self.clock).await;' \
    '    // a comment naming wall_now() is prose' \
    '    let at = boss_clock_client::wall_now();' \
    '    let x = now_from_payload(ctx);' \
    '}' \
    '#[cfg(test)]' \
    'mod tests {' \
    '    fn t() { let _ = boss_clock_client::wall_now(); }' \
    '}' >"$whole/handlers/fixture.rs"
  handler_clock_violations "$whole/handlers"
  want=("$whole/handlers/fixture.rs:2:    let now = boss_clock_client::now_from(&self.clock).await;"
        "$whole/handlers/fixture.rs:4:    let at = boss_clock_client::wall_now();")
  if [ "${handler_hits[*]}" != "${want[*]}" ]; then
    echo "self-test FAIL: the handler pass named ${#handler_hits[@]} line(s):"
    printf '    %s\n' "${handler_hits[@]}"
    echo "  where it should name exactly lines 2 and 4 of the fixture"
    st_fail=1
  fi
  # The window pass (backlog 5fb858ea): wall_now() as an operand of + or
  # -, either side, wrapped onto the next line, or through chrono's
  # arithmetic methods, is named; a comparison, a bare stamp, prose, the
  # injected clock's window, the function's own `->` and a #[cfg(test)]
  # item are not.
  mkdir -p "$whole/window"
  printf '%s\n' \
    'fn window(c: &Arc<dyn ClockClient>, h: i64) {' \
    '    let since = boss_clock_client::wall_now() - chrono::Duration::hours(h);' \
    '    let wrapped =' \
    '        boss_clock_client::wall_now()' \
    '            - chrono::Duration::hours(h);' \
    '    let exp = wall_now().timestamp() + 60;' \
    '    let age = then.signed_duration_since(boss_clock_client::wall_now());' \
    '    let left = deadline - wall_now();' \
    '    let fresh = expires_at <= boss_clock_client::wall_now().timestamp();' \
    '    let at = boss_clock_client::wall_now();' \
    '    // wall_now() - Duration::hours(h) is prose' \
    '    let ok = boss_clock_client::now_from(c).await - chrono::Duration::hours(h);' \
    '}' \
    'pub fn wall_now() -> chrono::DateTime<Utc> {' \
    '    Utc::now()' \
    '}' \
    '#[cfg(test)]' \
    'mod tests {' \
    '    fn t() { let _ = boss_clock_client::wall_now() - chrono::Duration::minutes(1); }' \
    '}' >"$whole/window/fixture.rs"
  wall_window_violations "$whole/window"
  got_lines=()
  for hit in "${wall_window_hits[@]}"; do
    rest="${hit#*:}"
    got_lines+=("${rest%%:*}")
  done
  if [ "${got_lines[*]}" != "2 4 6 7 8" ]; then
    echo "self-test FAIL: the window pass named line(s) '${got_lines[*]}' of the fixture:"
    printf '    %s\n' "${wall_window_hits[@]}"
    echo "  where it should name exactly lines 2 4 6 7 8"
    st_fail=1
  fi
  if [ "$st_fail" -eq 0 ]; then
    echo "no-wallclock --self-test: ok (cfg(test) exemption is bounded to the item; a whole-file test module is exempt by its parent's declaration; the handler pass names a production wall_now/now_from and nothing else; the window pass names wall_now() arithmetic and no comparison or stamp)"
    exit 0
  fi
  echo "no-wallclock --self-test: FAILED — the cfg(test) exemption is leaking past the item it applies to, or misreads a whole-file test module."
  exit 1
fi

# Drop doc-comment lines (`///` or `//` with Utc::now in prose).
# Match `Utc::now` on a word boundary: catches `chrono::Utc::now()`,
# bare `Utc::now()` (after `use chrono::Utc;`), and the
# function-reference form `unwrap_or_else(Utc::now)`. The `\b`
# excludes identifiers like `now_from`. All leak the same way.
raw_hits=$(search | grep -v '^[^:]*:\s*[0-9]*:\s*//' || true)

hits=""
while IFS= read -r line; do
  [ -z "$line" ] && continue
  file="${line%%:*}"
  rest="${line#*:}"
  lineno="${rest%%:*}"
  if [ "$(in_cfg_test_item "$file" "$lineno")" = "test" ]; then
    continue
  fi
  hits+="$line"$'\n'
done <<<"$raw_hits"

violations=0
violation_lines=()
while IFS= read -r line; do
  [ -z "$line" ] && continue
  # Lines look like: path/to/file.rs:LINE:code
  file="${line%%:*}"
  if ! is_allowed "$file"; then
    violation_lines+=("$line")
    violations=$((violations + 1))
  fi
done <<<"$hits"

# The Rust, SQL and window passes walk every Rust file under crates/, the handler
# pass one crate of them (and refuses its own zero below); zero means the tree
# moved, not that nothing stamps wallclock.
lint_scanned "$LINT" "$(find crates -type f -name '*.rs' | wc -l | tr -d ' ')" "Rust file(s) under crates/ (all four passes)"

if [ "$violations" -eq 0 ]; then
  echo "no-wallclock (Rust): clean"
else
  echo "no-wallclock (Rust): $violations violation(s) — these production callsites stamp wallclock instead of routing through state.clock.now():"
  echo
  for line in "${violation_lines[@]}"; do
    echo "  $line"
  done
  echo
  echo "Fix: replace with \`state.clock.now().await.now\` (in async handlers)"
  echo "or pass a DateTime<Utc> argument from a clock-routed caller."
  echo "Why, and the full allowlist: the header of this script."
  echo "History: v1.0.5 commit 1a862d9a, and #68 (116k mis-stamped rows)."
fi

# ============================================================
# SQL wallclock pass (#78 — v1.0.8)
# ============================================================
#
# The Rust pass above catches Utc::now() and friends. v1.0.7
# fixed two production cases where the leak was inside a SQL
# *string* — boss-commerce's AR aging used PostgreSQL's
# CURRENT_DATE directly (wallclock at the DB layer), and the
# boss-ml declarative rules + plugins did the same. The audit
# found nine more sites of the same shape.
#
# This pass flags SQL `CURRENT_DATE` / `CURRENT_TIMESTAMP` /
# `NOW()` inside Rust string literals where it's part of
# business-domain date arithmetic. Legitimate operational
# record-keeping (updated_at, created_at, deleted_at,
# closed_at, settled_at, expires_at lifecycle columns) is
# allowlisted on the line itself — these are wall-time
# concerns by design (when did the row get touched), not
# happened-on facts.
#
# Allowlist categories on the line:
# - `<col>_at = NOW()` for the operational lifecycle columns
# - `expires_at [<>=]* NOW()` for policy/auth expiry checks
# - `COALESCE($N, NOW()|CURRENT_DATE)` — caller-supplied wins,
#   wallclock is just the fallback at the API boundary
sql_search() {
  if command -v rg >/dev/null 2>&1; then
    rg -n --type rust '(CURRENT_DATE|CURRENT_TIMESTAMP|\bNOW\s*\(\s*\))' crates/
  else
    grep -rn --include='*.rs' -E '(CURRENT_DATE|CURRENT_TIMESTAMP|\bNOW\s*\(\s*\))' crates/ || true
  fi
}

# Patterns on the same line that make a wallclock SQL call OK.
# Keep this list small and explicit. Any new column joins the
# allowlist only if the audit log doesn't read from it.
sql_allow_line() {
  local line_content="$1"
  # Operational lifecycle columns: when did the row get touched.
  # Not business-domain dates; never read into audit_log payloads.
  # delivered_at is the event-outbox relay's bookkeeping stamp — the
  # audit row's `timestamp` comes from the Event's own clock-routed
  # field; delivered_at only drives the pending-row filter.
  # first_seen_at/last_seen_at are spelled out because the `\b` above
  # means a bare `seen_at` alternative does NOT match the prefixed
  # forms (`_` is a word character, so there is no boundary before
  # `seen`). They were the design-doc indexer's bookkeeping — which
  # docs failed to parse and when it last tried — and that table went
  # with the indexer on 2026-09-10; the two names stay in the
  # vocabulary because the shape is a general one and the next
  # first-seen/last-seen column should not have to re-earn it.
  if echo "$line_content" | grep -qE '\b(updated_at|created_at|deleted_at|closed_at|settled_at|published|locked_at|paid_at|sent_at|read_at|expires_at|received_at|claimed_at|started_at|finished_at|completed_at|opened_at|seen_at|first_seen_at|last_seen_at|delivered_at)\s*=\s*NOW\s*\(\s*\)'; then
    return 0
  fi
  # The sim-clock epoch anchor: `wall_anchor` records the real-world
  # instant the sim epoch was primed. Wallclock is correct here by
  # definition — it's the fixed reference sim-time is measured *from*,
  # not a business date stamped onto any event.
  if echo "$line_content" | grep -qE 'wall_anchor\s*=\s*NOW\s*\(\s*\)'; then
    return 0
  fi
  # The sim-clock pause anchor: `paused_at` records the real-world
  # instant the current pause started — the wall reference boss-clock
  # uses to freeze sim-time (same class as wall_anchor). Matches both
  # the direct `= NOW()` (restart-epoch pause-claim) and the
  # `= CASE WHEN $1 THEN NOW() ELSE NULL END` pause/resume form. Never
  # a business date stamped onto any event.
  if echo "$line_content" | grep -qE 'paused_at\s*=\s*(NOW\s*\(\s*\)|CASE)'; then
    return 0
  fi
  # The AGE of the oldest row by its `created_at` lifecycle column,
  # read against the same database clock that stamped it (DEFAULT
  # NOW()): an operational measurement of how long a row has waited,
  # never a business date. The outbox relay's report reads how long the
  # oldest undelivered event has waited on a dark bus (design ad9519bc
  # part c, backlog 2e45840a); a SIM clock has nothing to say about it.
  if echo "$line_content" | grep -qE 'NOW\s*\(\s*\)\s*-\s*MIN\s*\(\s*created_at\s*\)'; then
    return 0
  fi
  # Expiry checks against wallclock (policy rules, tokens).
  if echo "$line_content" | grep -qE 'expires_at\s*[<>!=]+\s*NOW\s*\(\s*\)'; then
    return 0
  fi
  # COALESCE($N, NOW()|CURRENT_DATE) — caller supplies, fallback
  # is wallclock at the API boundary. The inner $N is the
  # clock-aware path.
  if echo "$line_content" | grep -qE 'COALESCE\s*\(\s*\$[0-9]+,\s*(NOW\s*\(\s*\)|CURRENT_DATE)\s*\)'; then
    return 0
  fi
  # Sequence + UUID generation columns appearing alongside NOW()
  # on the same line (e.g. `gen_random_uuid(), NOW(), ...` in
  # tests — covered by tests/ path filter above, but tolerate
  # in case the same pattern surfaces in dev tools).
  if echo "$line_content" | grep -qE 'gen_random_uuid|nextval'; then
    return 0
  fi
  # INSERT/UPSERT VALUES tuple where NOW() is a positional column
  # value (the column declaration is on the previous line).
  # Pattern: `VALUES (...positional args..., NOW())`. The column
  # name is in the INSERT column list above — these are always
  # operational `_at` columns when NOW() appears in this position.
  if echo "$line_content" | grep -qE 'VALUES\s*\([^)]*NOW\s*\(\s*\)\s*\)'; then
    return 0
  fi
  return 1
}

# File-level allowlist for SQL wallclock — files whose entire
# SQL surface is operational/record-keeping or pre-Clock-as-service
# scaffolding the rest of the codebase doesn't depend on yet.
sql_is_file_allowed() {
  local file="$1"
  # Same blanket allow as Rust pass for clock crates, in_memory,
  # port.rs, tests, ml (predictions land in own table not audit_log).
  if is_test_file "$file"; then return 0; fi
  if [[ "$file" == *"/in_memory.rs" ]]; then return 0; fi
  if [[ "$file" == *"/port.rs" ]]; then return 0; fi
  case "$file" in
    crates/core/boss-clock/*) return 0 ;;
    crates/core/boss-clock-client/*) return 0 ;;
    crates/core/boss-ml/*) return 0 ;;
    # boss-ml-plugins removed (#86) — ClockClient is threaded
    # through InferenceDispatcher's ctx.now; plugins source today
    # from ctx.now and bind it as a SQL param. Any new wallclock
    # here is a leak.
    # boss-policy SQL is operational + rule-expiry; the audit
    # confirmed nothing here writes to audit_log.
    crates/core/boss-policy/*) return 0 ;;
    # Post-#84 (P9 hexagonal split), the policy engine lives in
    # boss-policy-client. Its `check` method needs wallclock to
    # test whether user overrides are currently active per their
    # `expires_at` field — operator-controlled expiry, not
    # sim-time. Not audit-emitting.
    crates/core/boss-policy-client/src/engine.rs) return 0 ;;
    crates/core/boss-policy-client/src/in_memory.rs) return 0 ;;
    crates/core/boss-policy-client/src/predicates.rs) return 0 ;;
    crates/core/boss-policy-client/src/seed_loader.rs) return 0 ;;
    crates/core/boss-policy-client/src/defaults.rs) return 0 ;;
    # scheduling/postgres.rs + scheduling/rebuild.rs left this list
    # 2026-09-02 (packet d7b8158e): assignment status + calendar-token
    # writes now bind stamp.timestamp / ev.ts, so replay reproduces
    # the rows byte-identically. Any new NOW() there is a leak.
    # Registry row-creation timestamps (reference data, not audit).
    crates/core/boss-jobs/src/registry.rs) return 0 ;;
    # Messages-events purge daemon — operates on the mutable
    # messages_events log, not audit_log.
    crates/modules/boss-messages/src/bin/boss_messages_events_purge.rs) return 0 ;;
    # Sim binary writes sim_clock metadata; the bus-side audit
    # comes from elsewhere.
    crates/tenants/boss-brewery-engine/src/bin/boss_brewery_sim.rs) return 0 ;;
  esac
  return 1
}

raw_sql=$(sql_search | grep -v '^[^:]*:\s*[0-9]*:\s*//' || true)
sql_violations=0
sql_violation_lines=()
while IFS= read -r line; do
  [ -z "$line" ] && continue
  file="${line%%:*}"
  if sql_is_file_allowed "$file"; then
    continue
  fi
  # Strip the file:line: prefix to get the code content.
  code="${line#*:}"
  code="${code#*:}"
  if sql_allow_line "$code"; then
    continue
  fi
  rest="${line#*:}"
  lineno="${rest%%:*}"
  if policy_operational_insert_allowed "$file" "$file" "$lineno"; then
    continue
  fi
  sql_violation_lines+=("$line")
  sql_violations=$((sql_violations + 1))
done <<<"$raw_sql"

if [ "$sql_violations" -eq 0 ]; then
  echo "no-wallclock (SQL): clean"
else
  echo "no-wallclock (SQL): $sql_violations violation(s) — business-domain SQL reads wallclock instead of binding from ClockClient:"
  echo
  for line in "${sql_violation_lines[@]}"; do
    echo "  $line"
  done
  echo
  echo "Fix: bind \`today\` as a SQL parameter (\`\$1::date\`) sourced from"
  echo "\`state.clock.now().await.now.date_naive()\`. Same pattern as"
  echo "v1.0.7 commit c70455e5 (boss-commerce AR aging) and a39bec22 (boss-ml)."
fi

# The handler pass (see its definition above). A crate with no Rust
# files under its src/ has moved, and a pass that read nothing certifies
# nothing (lib/scanned.sh's rule; the one `scanned` line above covers
# every file this pass reads, so it refuses here rather than print a
# second).
allowlist_paths_exist "$LINT" "${HANDLER_CLOCK_ALLOWED[@]}"
handler_files=$(find "$HANDLERS_SRC" -type f -name '*.rs' | wc -l | tr -d ' ')
if [ "${handler_files:-0}" -eq 0 ]; then
  echo "no-wallclock (dispatcher handlers): scanned 0 Rust files under $HANDLERS_SRC — refusing; the crate has moved, fix HANDLERS_SRC." >&2
  exit 1
fi
handler_clock_violations "$HANDLERS_SRC"
handler_violations=${#handler_hits[@]}
if [ "$handler_violations" -gt 0 ]; then
  echo "no-wallclock (dispatcher handlers): $handler_violations violation(s) — a handler reads a clock where the firing's own instant belongs:"
  echo
  printf '  %s\n' "${handler_hits[@]}"
  echo
  echo "Fix: stamp or measure with \`ctx.firing_instant()?\` (a fact or a tick),"
  echo "\`ctx.firing_day()?\` (a clock day), or \`ctx.firing_instant_or_day_start()?\`"
  echo "(a day-fired measurement). A real-time use that is correct goes on"
  echo "HANDLER_CLOCK_ALLOWED with its reason. Why: backlog 2b03a2df, eabc5943."
else
  echo "no-wallclock (dispatcher handlers): clean"
fi

# The window pass (see its definition above), over the same Rust files
# the Rust pass read.
allowlist_paths_exist "$LINT" "${WALL_WINDOW_ALLOWED[@]}"
wall_window_violations crates
window_violations=${#wall_window_hits[@]}
if [ "$window_violations" -gt 0 ]; then
  echo "no-wallclock (wall-clock windows): $window_violations violation(s) — a window or a deadline is cut from wall_now(), the record-stamp clock:"
  echo
  printf '  %s\n' "${wall_window_hits[@]}"
  echo
  echo "Fix: cut it from the injected clock — \`boss_clock_client::now_from(&state.clock).await\`"
  echo "minus the Duration, or a \`now\` the handler already read from it. A real-time"
  echo "window that is correct goes on WALL_WINDOW_ALLOWED with its reason."
  echo "Why: backlog 5fb858ea (every boss-jobs gate red on 2026-10-15; fixed by #1190)."
else
  echo "no-wallclock (wall-clock windows): clean"
fi

total=$((violations + sql_violations + handler_violations + window_violations))
if [ "$total" -gt 0 ]; then
  exit 1
fi
allowlist_entries_used "$LINT" "$allow_used" "${ALLOWED_PREFIXES[@]}" "${ALLOWED_FILES[@]}"
allowlist_entries_used "$LINT" "$handler_allow_used" "${HANDLER_CLOCK_ALLOWED[@]}"
allowlist_entries_used "$LINT" "$wall_window_allow_used" "${WALL_WINDOW_ALLOWED[@]}"
exit 0
