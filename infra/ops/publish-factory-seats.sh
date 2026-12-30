#!/usr/bin/env bash
# publish-factory-seats — publish, at the jobs API's door, the factory seat
# draft the platform owner approved with their passkey, and read it back.
#
#   publish-factory-seats.sh --plan <revision> <draft-sha256>
#   publish-factory-seats.sh <revision> <draft-sha256> <plan-sha256>
#
# WHY IT EXISTS (design 1bd241ef Q1, backlog 37e71bb1). The first factory
# seat revision, and any that changes which executor a seat runs, publishes
# only with the platform owner's separate recorded approval: an ops-request
# whose approve step they signed for this verb and these two words
# (crates/core/boss-jobs/src/factory_seats/approval.rs). This is the
# runner's half: the plan the passkey signs, and the one call that hands the
# door the request it rides. plan-a-factory-seat-publication runs --plan;
# publish-factory-seats names it as its plan_verb (design 17835005).
#
# THE PLAN SHOWS THE SEATS. A digest means nothing to a reader, so the plan
# reads the saved draft and prints each seat it binds. It recomputes the
# digest from the document it prints (compact JSON, sorted keys), so what is
# shown is what the digest names. A draft never changes, so the plan renders
# the same bytes at the approval and before the write. The request's id is in
# the bytes. Their sha256 goes on stderr as `plan-sha256: <hex>`.
#
# WHO PUBLISHES. The runner's own account, with the machine token every
# runner write carries. That name approves nothing: the door judges the
# request's passkey stamp from the record, in the publishing transaction.
#
# THE EFFECT IS READ BACK. No door reads a published revision, so the same
# request is posted again. The door finds the exact draft first (another
# digest is a 404), then refuses a revision that is not the next one with
# HTTP 409 and the `newest` it has published. A `newest` at or past this
# revision, on that 409, is the published record. Only that prints the effect
# line. When the first POST never reached the door the second one publishes
# (HTTP 200), and a third reads it back. A refusal is posted once.
#
# Exit 78 is a refusal (the request was wrong, or its plan moved since it
# was signed); 1 is a draft not read, a write the door refused or a
# publication not read back. At most four calls of 25 s each, inside 120 s.
set -uo pipefail

ME=publish-factory-seats
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
# At most 15 digits: jq holds a number exactly to 2^53.
REVISION_RE='^[1-9][0-9]{0,14}$'
SHA_RE='^[0-9a-f]{64}$'
UUID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }
say() { echo "$ME: $*" >&2; }

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 2 ] || refuse "usage: $ME --plan <revision> <draft-sha256>"
else
    [ $# -eq 3 ] || refuse "usage: $ME <revision> <draft-sha256> <plan-sha256> — this publishes only under an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-factory-seat-publication verb)"
    [[ "$3" =~ $SHA_RE ]] || refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
REVISION="$1"
DIGEST="$2"
[[ "$REVISION" =~ $REVISION_RE ]] || refuse "the revision must be a decimal number from 1, without leading zeros, got '$REVISION'"
[[ "$DIGEST" =~ $SHA_RE ]] || refuse "the draft digest must be 64 lowercase hex characters, got '$DIGEST'"
REQUEST="${OPS_REQUEST_ID:-}"
[[ "$REQUEST" =~ $UUID_RE ]] \
    || refuse "OPS_REQUEST_ID is '$REQUEST', not a request id — the runner hands every verb the request it runs, and the door judges exactly that request"
for tool in jq sha256sum curl; do
    command -v "$tool" >/dev/null 2>&1 || fail "$tool is not on PATH — no evidence is not a plan"
done

WORK=$(mktemp -d) || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# shellcheck source=infra/lib/jq.sh
. "$REPO/infra/lib/jq.sh" || fail "infra/lib/jq.sh is not in this checkout, so an empty answer would read as a pass"
# shellcheck source=infra/lib/sor.sh
. "$REPO/infra/lib/sor.sh"
[ -n "${BOSS_JOBS_URL:-}" ] \
    || fail "BOSS_JOBS_URL is not set (${BOSS_SOR_ENV:-/etc/boss/sor.env} carries none), so the seat registry has no address. Nothing was published"
BASE="${BOSS_JOBS_URL%/}"
DRAFT_PATH="/api/factory-seats/drafts/$REVISION/$DIGEST"
# The machine token, in a 0600 header file and never in argv.
MT_HDR=""
if [ -r "$REPO/infra/lib/secret-header.sh" ]; then
    # shellcheck source=infra/lib/secret-header.sh
    . "$REPO/infra/lib/secret-header.sh"
    machine_token_header MT_HDR "$BASE" || MT_HDR=""
fi
ACTOR="${BOSS_ACTOR:-automation:ops-runner}"
BOSS_USER=$(jq -cn --arg id "$ACTOR" '{id: $id, role: "platform-admin", access_tier: "operator",
    territory_account_ids: [], direct_report_ids: [], department: "platform"}') \
    || fail "could not encode the caller's identity. Nothing was published"

# call <answer file> <path> [curl words] — one bounded call. Sets `code`, the
# HTTP status (empty when no answer came), and `send_rc`, the transport's exit.
call() {
    local out="$1" path="$2"
    shift 2
    : > "$out"
    curl -q -sS --max-time 25 -o "$out" -w '%{http_code}' -H "x-boss-user: $BOSS_USER" \
        ${MT_HDR:+-H "$MT_HDR"} "$@" "$BASE$path" > "$WORK/code" 2> "$WORK/send.err"
    send_rc=$?
    code=""
    [ "$send_rc" -eq 0 ] && code=$(cat "$WORK/code")
}
# The door's words, one line, bounded.
why_of() { jq -r '(.reason // "") | tostring | .[0:600] | gsub("[[:cntrl:]]"; " ")' "$1" 2>/dev/null; }
answer_of() {
    if [ -z "$code" ]; then echo "nothing, transport exit $send_rc"; else echo "HTTP $code"; fi
}

# --- the plan: the saved draft, shown, and what the door does -------------
call "$WORK/draft" "$DRAFT_PATH" -X GET
[ "$code" = 200 ] \
    || fail "the saved draft of revision $REVISION could not be read: the door answered $(answer_of) ($(why_of "$WORK/draft")). No plan was rendered and nothing was published"
jq_doc_file "$WORK/draft" && jq -e --argjson n "$REVISION" --arg d "$DIGEST" \
    '.revision == $n and .digest == $d and .document.revision == $n and (.document.seats | type == "array")' \
    "$WORK/draft" >/dev/null 2>&1 \
    || fail "the door answered some other record than draft $REVISION at $DIGEST. Nothing was published"
READ_DIGEST=$(jq -cSj '.document' "$WORK/draft" | sha256sum | cut -c1-64)
[ "$READ_DIGEST" = "$DIGEST" ] \
    || fail "the document the door returned hashes to ${READ_DIGEST:-nothing}, not $DIGEST, so it is not the draft the request names. Nothing was published"

# Every value is printed as JSON, so none of the draft's own text can start
# a line of the plan.
render() {
    echo "publish factory seat revision $REVISION, draft sha256 $DIGEST, on ops-request $REQUEST"
    jq -r '.document as $doc
        | "it holds \($doc.seats | length) seats; the default seat is \($doc.default_seat | @json)",
          ($doc.seats[]
            | "  seat \(.name | @json), id \(.id | @json): agent \(.agent | @json), cli \(.cli | @json), pull \(.pull | @json), pause \(.pause_seconds | @json) s, interactive twin \(.interactive_twin | @json)")' \
        "$WORK/draft" || return 1
    echo "the act: POST $DRAFT_PATH/publish {\"approval\": \"$REQUEST\"}, by the ops runner's account"
    echo "the jobs API, in the publishing transaction:"
    echo "  reads that exact draft, and refuses unless revision $((REVISION - 1)) is the newest published (0 means none)"
    echo "  checks every seat's agent against the registered executors again"
    echo "  requires ops-request $REQUEST to be approved for verb $ME with args [$REVISION, $DIGEST], with a presence stamp by an approver"
    echo "  records the revision and the fact jobs.factory_seat.published, which names this request and its approver"
    echo "publishing starts, stops and moves no seat, and a published revision is never changed: a later one replaces it"
}
render > "$WORK/plan" || fail "the draft could not be rendered. Nothing was published"
HASH=$(sha256sum "$WORK/plan" | cut -c1-64)
[[ "$HASH" =~ $SHA_RE ]] || fail "sha256sum gave no hash of the plan"

if [ "$PLAN" = 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write: only the plan that was signed -----------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    refuse "today's plan (above) hashes to $HASH, not the approved $APPROVED — the plan moved since it was signed. File the request again and approve its fresh plan. Nothing was published"
fi
cat "$WORK/plan"
say "plan $APPROVED still holds — publishing"
jq -cn --arg r "$REQUEST" '{approval: $r}' > "$WORK/body" \
    || fail "could not encode the request's body. Nothing was published"
publish() {
    call "$1" "$DRAFT_PATH/publish" -X POST -H "content-type: application/json" --data-binary @"$WORK/body"
}
# kind_of <answer file> — made: 200 naming this draft. standing: the 409
# whose newest published revision is this one or later. unknown: no answer or
# a 5xx, which says nothing of whether it committed. refused: any other 4xx.
kind_of() {
    case "$code" in
        200)
            jq_doc_file "$1" && jq -e --argjson n "$REVISION" --arg d "$DIGEST" '.revision == $n and .digest == $d' "$1" >/dev/null 2>&1 \
                && { echo made; return; }
            echo other ;;
        409)
            jq_doc_file "$1" && jq -e --argjson n "$REVISION" '(.newest | type == "number") and .newest >= $n' "$1" >/dev/null 2>&1 \
                && { echo standing; return; }
            echo refused ;;
        4??) echo refused ;;
        '' | 5??) echo unknown ;;
        *) echo other ;;
    esac
}

publish "$WORK/first"
first=$(kind_of "$WORK/first")
said=$(answer_of)
case "$first" in
    made) echo "the door answered $said: revision $REVISION published" ;;
    standing) echo "the door answered $said: revision $REVISION was already published, so this run wrote nothing" ;;
    refused) fail "the door refused ops-request $REQUEST (HTTP $code): $(why_of "$WORK/first"). A refusal writes nothing, so nothing was published" ;;
    *) echo "the door answered $said ($(why_of "$WORK/first")$(head -c 300 "$WORK/send.err" | tr '\n' ' ')) — asking again to learn whether it landed" ;;
esac

# --- the read-back --------------------------------------------------------
publish "$WORK/back"
back=$(kind_of "$WORK/back")
read_from="$WORK/back"
if [ "$back" = made ] && [ "$first" != made ] && [ "$first" != standing ]; then
    echo "the door answered the second POST HTTP 200: the first did not land and this one published; reading it back"
    said="$said, then HTTP 200"
    publish "$WORK/again"
    back=$(kind_of "$WORK/again")
    read_from="$WORK/again"
fi
[ "$back" = standing ] \
    || fail "the publication is NOT proven: reading it back answered $(answer_of) ($(why_of "$read_from")), where a published revision answers HTTP 409 naming a newest revision at or past $REVISION. This run's POST answered $said"
echo "$ME: revision $REVISION is published from draft $DIGEST — read back on ops-request $REQUEST; this run's POST answered $said"
