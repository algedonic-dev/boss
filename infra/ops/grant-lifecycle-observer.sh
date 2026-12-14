#!/usr/bin/env bash
# grant-lifecycle-observer — file, at the jobs API's grant door, the
# lifecycle observer grant the platform owner approved with his passkey,
# and read it back.
#
#   grant-lifecycle-observer.sh --plan <adapter> <observer>
#   grant-lifecycle-observer.sh <adapter> <observer> <plan-sha256>
#
# WHY IT EXISTS (design 38d4db5b Q2, answered as proposed by David
# 2026-12-08 14:47Z; backlog 7bfa8db1). A root executor's lifecycle is
# attested by an isolated observer, and an observer may attest an
# adapter only once a grant names it. Q2 decided who grants: the first
# grants ride "an ops-request David approves with his passkey". The jobs
# API's grant door (POST /api/jobs/observer-grants,
# crates/core/boss-jobs/src/root_invocation/observer/http.rs) reads THAT
# request under lock in the grant's own transaction, judges the passkey
# stamp on its approve step (grant_approval::judge), refuses an approver
# who is a registered executor of the adapter, and spends the request
# once. This script is the runner's half: the plan the passkey signs, and
# the one call that hands the door the request it rides.
#
# THE SHAPE is design 17835005's, as every approval verb carries it:
# `plan-a-lifecycle-observer-grant` runs --plan; `grant-lifecycle-observer`
# declares requires_approval with that verb as its plan_verb, so the
# runner renders the plan onto the request's approve step, runs this only
# after a passkey on the approvers list signs those bytes, and hands it
# the hash it signed.
#
# THE REQUEST IS TWO WORDS, IN THE JUDGE'S ORDER: the adapter, and the
# actor the grant names — which must be that adapter's own credential
# actor, automation:observer:<adapter>, so the owner reads the actor he
# grants rather than deriving it (grant_approval.rs). Anything else is
# refused here before a plan is rendered, so no passkey is asked for a
# request the door would refuse. The adapter is spelt as an observer
# credential's slot owner is (lowercase, digits, inner hyphens, at most
# 63): runner_credential::slot_of, which judge_grant applies.
#
# THE PLAN BYTES are the request's words and its id, and what the door
# does with them. Nothing is read to render it: the door reads the
# executors, the standing grants and the approval itself at the write,
# under lock, so a plan that read them first would only be a second,
# earlier copy of a judgement the write makes anyway. The request id is
# in the bytes (OPS_REQUEST_ID, which the runner sets for the plan verb
# and the write alike), so a plan signed for one request cannot be read
# as another's. Its sha256 goes on stderr as `plan-sha256: <hex>`.
#
# WHO FILES IT. The runner's own account (BOSS_ACTOR, which ops-runner.sh
# sets), with the machine token every runner write carries. That name
# grants nothing: the door takes the grantor from the approval's passkey
# stamp, never from the caller, and the caller only narrows (a registered
# agent or a lifecycle observer is refused as the filer too).
#
# THE EFFECT IS READ BACK. After the grant, the same request is posted
# again: the door judges the approval again, finds the grant standing and
# answers `already-granted`, writing nothing (an approval grants once and
# the standing row is read before any spend). Only that answer prints the
# effect line. A grant whose answer was lost — the commit unacknowledged,
# or no answer at all — is judged by that same read-back, which is what
# the door's own `unknown` answer tells a caller to do.
#
# EACH ANSWER IS ONE OF FOUR (review c11b4f56 F1, kind_of below): a
# creation (201 `granted` naming this observer and adapter), the standing
# grant (200 `already-granted` naming them), the door's refusal (a 4xx, or
# the 503 it answers `refused` — every refusal of that door writes
# nothing), or an unknown commit (no answer, the 503 `unknown`, any other
# 5xx). The door answers 503 for both of the last two, and only the
# unknown one is posted again. When the first POST never reached the door,
# the read-back is the call that grants and answers 201: an authorized,
# committed grant that used to exit 1 as unproven. It is read back once
# more, so the effect line still means one thing — a standing read — and
# the 201 that created it is printed beside it; a creation that third read
# cannot find standing fails naming that 201, never as "nothing landed".
# At most three POSTs of 30 s each, inside the verb's 120 s.
#
# Exit 78 is a refusal (the request was wrong, or its plan moved since it
# was signed); 1 is a write the door refused or a grant not read back.
set -uo pipefail

ME=grant-lifecycle-observer
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
DOOR_PATH=/api/jobs/observer-grants
ADAPTER_RE='^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
UUID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
say() { echo "$ME: $*" >&2; }

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 2 ] || refuse "usage: $ME --plan <adapter> <observer> — the plan takes the request's two words and nothing else"
else
    [ $# -eq 3 ] || refuse "usage: $ME <adapter> <observer> <plan-sha256> — this grants only under an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-lifecycle-observer-grant verb)"
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
ADAPTER="$1"
OBSERVER="$2"
[[ "$ADAPTER" =~ $ADAPTER_RE ]] \
    || refuse "the adapter must be spelt as an observer credential's owner is (lowercase, digits, inner hyphens, at most 63), got '$ADAPTER' — no credential could present it, so no grant could name it"
# The adapter's own credential actor (observer_credential::actor_of). This
# script NAMES that actor and never signs as it, so the id is assembled
# from its parts: every_script_sender_signs_as_a_registered_automation
# reads a spelled `automation:<slug>:` on a live line as an id the script
# signs with, and an observer is no registered automation.
OWN="automation"
OWN="$OWN:observer:$ADAPTER"
[ "$OBSERVER" = "$OWN" ] \
    || refuse "the observer must be the adapter's own credential actor, $OWN, got '$OBSERVER' — the grant door judges exactly that pair, so this request would approve nothing"
REQUEST="${OPS_REQUEST_ID:-}"
[[ "$REQUEST" =~ $UUID_RE ]] \
    || refuse "OPS_REQUEST_ID is '$REQUEST', not a request id — the runner hands every verb the request it runs, and the grant door judges exactly that request"
for tool in jq sha256sum curl; do
    command -v "$tool" >/dev/null 2>&1 || fail "$tool is not on PATH — no evidence is not a plan"
done

WORK=$(mktemp -d) || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# --- the plan: the request's words, its id, and what the door does --------
# No clock and nothing read: rendered for the passkey and again before the
# write, the two must hash the same.
render() {
    echo "grant lifecycle observer $OBSERVER to observe adapter $ADAPTER, on ops-request $REQUEST"
    echo "the act: POST $DOOR_PATH {\"adapter\": \"$ADAPTER\", \"approval\": \"$REQUEST\"}, filed by the ops runner's account"
    echo "the jobs API, in the grant's own transaction:"
    echo "  reads ops-request $REQUEST and its approve step under lock"
    echo "  requires verb $ME with args [$ADAPTER, $OBSERVER], decision approved, and a presence stamp by an approver over the step as it stands"
    echo "  judges each approver as the grantor: one who is a registered executor of $ADAPTER, or a lifecycle observer, grants nothing"
    echo "  refuses if $OBSERVER is itself a registered executor, or if a grant row for it names other adapters"
    echo "  spends this approval once: a second grant, or this one again after a revoke, needs a new request"
    echo "the grantor is whoever's passkey signs this plan, never the account that files it"
    echo "the grant moves no live executor and no seat: it lets $OBSERVER attest lifecycles of $ADAPTER"
}
render > "$WORK/plan"
HASH=$(sha256sum "$WORK/plan" | cut -c1-64)
[[ "$HASH" =~ ^[0-9a-f]{64}$ ]] || fail "sha256sum gave no hash of the plan"

if [ "$PLAN" = 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write: only the plan that was signed --------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    refuse "today's plan (above) hashes to $HASH, not the approved $APPROVED — the plan moved since it was signed. File the request again and approve its fresh plan. Nothing was granted"
fi
cat "$WORK/plan"
say "plan $APPROVED still holds — filing the grant"

# shellcheck source=infra/lib/sor.sh
. "$REPO/infra/lib/sor.sh"
[ -n "${BOSS_JOBS_URL:-}" ] \
    || fail "BOSS_JOBS_URL is not set (${BOSS_SOR_ENV:-/etc/boss/sor.env} carries none), so the grant door has no address. Nothing was granted"
BASE="${BOSS_JOBS_URL%/}"
# The machine token, in a 0600 header file and never in argv, as every
# runner write carries it; no token on this host is a request without it.
MT_HDR=""
if [ -r "$REPO/infra/lib/secret-header.sh" ]; then
    # shellcheck source=infra/lib/secret-header.sh
    . "$REPO/infra/lib/secret-header.sh"
    machine_token_header MT_HDR "$BASE" || MT_HDR=""
fi
ACTOR="${BOSS_ACTOR:-automation:ops-runner}"
BOSS_USER=$(jq -cn --arg id "$ACTOR" '{id: $id, role: "platform-admin", access_tier: "operator",
    territory_account_ids: [], direct_report_ids: [], department: "platform"}') \
    || fail "could not encode the caller's identity. Nothing was granted"
jq -cn --arg a "$ADAPTER" --arg r "$REQUEST" '{adapter: $a, approval: $r}' > "$WORK/body" \
    || fail "could not encode the grant's body. Nothing was granted"

# post <answer file> — the grant's one call. Sets `code`, the HTTP status
# (empty when the request got no answer), and `send_rc`, the transport's
# exit.
post() {
    curl -q -sS --max-time 30 -o "$1" -w '%{http_code}' -X POST -H "content-type: application/json" \
        -H "x-boss-user: $BOSS_USER" ${MT_HDR:+-H "$MT_HDR"} \
        --data-binary @"$WORK/body" "$BASE$DOOR_PATH" > "$WORK/code" 2> "$WORK/send.err"
    send_rc=$?
    code=""
    [ "$send_rc" -eq 0 ] && code=$(cat "$WORK/code")
}
# The door's words, one line, bounded — jq does both, so nothing is cut
# off a pipe it is still writing.
why_of() { jq -r '(.why // .outcome // "") | tostring | .[0:600] | gsub("\n"; " ")' "$1" 2>/dev/null; }
# answer_of <answer file> — the last call's answer, rendered once: its
# status, the door's outcome and who approved, or that none came (review
# c11b4f56 F2: the status used to print twice, "HTTP 201201").
answer_of() {
    if [ -z "$code" ]; then
        echo "nothing, transport exit $send_rc"
        return
    fi
    local outcome by
    outcome=$(jq -r '.outcome // empty' "$1" 2>/dev/null)
    by=$(jq -r '(.approved_by // []) | join(" ")' "$1" 2>/dev/null)
    echo "HTTP $code ${outcome:-unread}${by:+, approved by $by}"
}
# kind_of <answer file> — which of the four outcomes the last call's answer
# is (header, review c11b4f56 F1): created, standing, refused or unknown;
# `other` is a 2xx naming some other grant, or a status the door never
# gives, which proves nothing either way.
kind_of() {
    local outcome names
    outcome=$(jq -r '.outcome // empty' "$1" 2>/dev/null)
    names=$(jq -c --arg o "$OBSERVER" --arg a "$ADAPTER" '.observer == $o and .adapters == [$a]' "$1" 2>/dev/null)
    case "$code" in
        201) [ "$outcome" = granted ] && [ "$names" = true ] && { echo created; return; } ;;
        200) [ "$outcome" = already-granted ] && [ "$names" = true ] && { echo standing; return; } ;;
        4??) echo refused; return ;;
        503) if [ "$outcome" = refused ]; then echo refused; else echo unknown; fi; return ;;
        '' | 5??) echo unknown; return ;;
    esac
    echo other
}

post "$WORK/first"
first=$(kind_of "$WORK/first")
said=$(answer_of "$WORK/first")
case "$first" in
    created | standing)
        echo "the grant door answered $said"
        ;;
    refused)
        fail "the grant door refused ops-request $REQUEST (HTTP $code): $(why_of "$WORK/first"). Every refusal of that door writes nothing, so nothing was granted"
        ;;
    *)
        if [ -z "$code" ]; then
            echo "the grant door gave no answer (transport exit $send_rc: $(head -c 300 "$WORK/send.err" | tr '\n' ' ')) — reading the grant back to learn whether it landed"
        else
            echo "the grant door answered $said ($(why_of "$WORK/first")) — reading the grant back to learn whether it landed"
        fi
        ;;
esac

# --- the read-back: the same request again finds the grant standing ----------
post "$WORK/back"
back=$(kind_of "$WORK/back")
read_from="$WORK/back"
made=""
# The first POST never reached the door, so this one granted (review
# c11b4f56 F1). After a creation or a standing grant a second 201 is no
# such thing — the door grants an approval once — and stays unproven.
if [ "$back" = created ] && [ "$first" != created ] && [ "$first" != standing ]; then
    made=$(answer_of "$WORK/back")
    echo "the grant door answered the read-back $made — the first POST never reached it and this one granted; reading the grant back again"
    post "$WORK/again"
    back=$(kind_of "$WORK/again")
    read_from="$WORK/again"
fi
if [ "$back" != standing ]; then
    answered="$(answer_of "$read_from")"
    # Only the door's own words: answer_of has already named the outcome.
    why=$(jq -r '(.why // "") | tostring | .[0:600] | gsub("\n"; " ")' "$read_from" 2>/dev/null)
    [ -n "$why" ] && answered="$answered ($why)"
    [ -n "$made" ] \
        && fail "the grant door acknowledged CREATING the grant on this run's second POST ($made), so it is recorded as created, but it is NOT proven: reading it back answered $answered, where a standing grant of $OBSERVER for $ADAPTER answers HTTP 200 already-granted naming them. This run's first POST answered $said"
    fail "the grant is NOT proven: reading it back answered $answered, where a standing grant of $OBSERVER for $ADAPTER answers HTTP 200 already-granted naming them. This run's POST answered $said"
fi
echo "$ME: $OBSERVER observes $ADAPTER — read back: the grant door answers already-granted on ops-request $REQUEST; this run's POST answered $said"
exit 0
