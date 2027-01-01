#!/usr/bin/env bash
# Read the configured SSH key files on this host and the published
# admission registry. Converge records the audit for David's review.
set +x
set -uo pipefail
export LC_ALL=C

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROLE="${1:-}"
case "$ROLE:$#" in
    hub:1) account=boss-kit-jump; actor=automation:boss-gcp-converge ;;
    forge:2) account="$2"; actor=automation:forge-converge ;;
    *) echo 'usage: audit-recovery-kit-keys.sh hub | forge <kit account>' >&2; exit 2 ;;
esac

# shellcheck source=infra/run-summary.sh
. "$HERE/../run-summary.sh"
# shellcheck source=infra/lib/sor.sh
. "$HERE/../lib/sor.sh"
# shellcheck source=infra/lib/secret-header.sh
. "$HERE/../lib/secret-header.sh"
# shellcheck source=infra/lib/jobs-pages.sh
. "$HERE/../lib/jobs-pages.sh"
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

unknown() {
    printf 'recovery-kit-key-audit: %s UNVERIFIED — %s\n' "$ROLE" "$1" >&2
    run_summary_field recovery_key_verdict unverified
    run_summary_field recovery_key_evidence "$ROLE: $1"
    exit 2
}

[ -n "${BOSS_JOBS_URL:-}" ] || unknown 'system-of-record route is unavailable'
work="$(mktemp -d)" || unknown 'private scratch directory is unavailable'
trap 'rm -rf -- "$work"' EXIT
reader="$(sor_reader_header "$actor")"
header=""
machine_token_header header "$BOSS_JOBS_URL" || unknown 'system-of-record reader is unavailable'
read_record() {
    curl -q -fsS --max-time 10 --max-redirs 0 --max-filesize 2097152 \
        ${header:+-H "$header"} -H "x-boss-user: $reader" "${BOSS_JOBS_URL%/}$1"
}
job_pages_get() {
    read_record "/api/jobs?$1" >"$work/page" &&
        jq_doc_file "$work/page" &&
        jq -e '.total <= 32' "$work/page" >/dev/null &&
        cat "$work/page"
}

kind=admit-a-tunnel-machine-key
# A staged file on disk confers no standing. An empty successful jobs
# list means none only when the same reader can see the live workflow.
read_record "/api/workflows/$kind" >"$work/workflow" 2>"$work/read-error" \
    || unknown 'published recovery-key workflow is unavailable'
jq_doc_file "$work/workflow" || unknown 'published recovery-key workflow returned no document'
jq -e --arg kind "$kind" '
    (if type == "object" and has("data") then .data else . end) |
    (if type == "array" then map(select(.status == "active")) | last else . end) |
    .kind == $kind and .status == "active" and
    (.version | type == "number" and . > 0)
' "$work/workflow" >/dev/null 2>&1 || unknown 'published recovery-key workflow cannot be identified'
decision=39bae465-44cc-406f-b630-470bb1caca0a
read_record "/api/jobs/$decision" >"$work/decision" 2>"$work/read-error" \
    || unknown 'signed recovery-key control packet is unreadable'
jq_doc_file "$work/decision" || unknown 'signed recovery-key control packet returned no document'
signer="$(jq -er --arg decision "$decision" '
    select(.id == $decision and .kind == "design-doc") |
    [.steps[] | select(.spec_slug == "review" and .status == "completed" and
        any(.metadata.resolutions[]?; .anchor == "Q3" and (.decision | type == "string" and length > 0))) |
        .completed_by | select(type == "string" and test("^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$"))] |
    select(length == 1) | .[0]
' "$work/decision" 2>/dev/null)" || unknown 'recovery-key decision signer cannot be established'
[ -n "$signer" ] || unknown 'recovery-key decision signer is absent'
read_job_pages "kind=$kind" "$work/registry" >"$work/registry.json" 2>"$work/read-error" \
    || {
        jq_doc_file "$work/page" && jq -e '.total > 32' "$work/page" >/dev/null 2>&1 \
            && unknown 'the recovery-key registry holds more than the 32 records this audit reads'
        unknown 'recovery-key registry could not be read whole'
    }

scan="$HERE/audit-deposit-keys.sh"
bash "$scan" --keys-files-of "$account" >"$work/key-files" 2>"$work/sshd-error" \
    || unknown 'sshd key files for the designated account could not be established'
mapfile -t files <"$work/key-files"
rc=0
bash "$scan" --recovery-kit "$ROLE" "$work/registry.json" "$signer" "${files[@]}" \
    >"$work/audit" 2>"$work/audit-error" || rc=$?
verdict="$(tail -n 1 "$work/audit")"
case "$rc:$verdict" in
    "0:recovery-kit-key-audit: complete $ROLE "*) word=clean ;;
    "1:recovery-kit-key-audit: complete $ROLE "*) word=findings ;;
    *) unknown 'authorization audit could not read and judge the complete inputs' ;;
esac

# The scanner bounds the whole set and only emits the classified lines
# after both reads succeed. Audience evidence is fingerprints and
# locations. No key, command, or caller-controlled comment enters this
# packet. The finding's identity preserves multiple findings on one key.
evidence="" output=""
while IFS= read -r line; do
    case "$line" in
        "RECOVERY-FINDING "*)
            finding="${line#RECOVERY-FINDING }"
            output+="${output:+$'\n'}RED recovery-kit-key-audit/$ROLE/${finding%% *} refused: ${finding#* — }"
            ;;
        "RECOVERY-PRESENT "*|"RECOVERY-ABSENT "*|"RECOVERY-UNREAD "*)
            evidence+="${evidence:+$'\n'}$line"
            ;;
    esac
done <"$work/audit"
[ "$word" = clean ] || [ -n "$output" ] || unknown 'finding verdict carried no findings'
if [ -n "${BOSS_RUN_SUMMARY_FILE:-}" ]; then
    # A failed summary write leaves the converge's unverified marker.
    # The filing rule must never receive a verdict without its findings.
    _run_summary_apply --arg word "$word" --arg output "$output" \
        --arg evidence "$verdict${evidence:+$'\n'$evidence}" \
        '. + {recovery_key_verdict: $word, recovery_key_output: $output, recovery_key_evidence: $evidence}'
fi
printf '%s\n' "$verdict"
