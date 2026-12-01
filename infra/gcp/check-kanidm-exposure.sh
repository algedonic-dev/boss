#!/usr/bin/env bash
# check-kanidm-exposure.sh — what can be known of the identity provider's
# exposure with no credential. The read-only ops verb
# `check-kanidm-exposure`, boss-gcp only; it takes nothing and changes
# nothing.
#
# WHY IT EXISTS (backlog 310872af, row B4 of design 8b43be21, decided by
# David 2026-11-29). Kanidm is the one public name with no Access
# application in front of it, and it has no manifest in this tree, so its
# version, its credential policy, its lockout and recovery state, the
# redirects it accepts and the age of its last backup were all NOT
# MEASURED. `boss` opens only once they are.
#
# SEVEN FACTS, each one line, each in one of four states:
#   KNOWN    read, and as the tree declares it
#   UNKNOWN  cannot be read with any authority the estate declares today.
#            Four are: an authenticated Kanidm read answers them and no
#            read credential for Kanidm is declared. Minting or placing
#            one is David's act, never this verb's.
#   UNREAD   should have answered and did not. Fails the run.
#   WRONG    read, and not as declared. Fails the run.
# UNKNOWN is never worded as a pass: it has its own count and its own
# place on the last line, whatever the exit.
#
# THE REDIRECTS, WITHOUT SIGNING IN. An OAuth2 server judges redirect_uri
# at the first step of a sign-in, before it knows who is asking, and a
# browser sends that step as a plain GET. So the verb sends it once for
# each redirect of the closed list infra/gcp/kanidm-exposure.json, naming
# no account, with the parameters the gateway sends (oidc.rs). It does not
# assume what a refusal LOOKS like: the list's `control` is a redirect
# nothing could register, and its answer is the refusal. A declared
# redirect must answer differently from it, an unregistered one the same;
# any third answer, or no difference, is UNREAD. An answer is compared by
# its status, where it redirects without its query, and the NAMES of the
# cookies it sets.
#
# THE BACKUP, WITHOUT OPENING IT. A Kanidm backup holds every credential,
# so it is judged by name, size and file time alone. That says a copy
# arrived, not that it restores.
#
# WHAT IT SENDS, AND HOW FAR. No credential: curl reads no curlrc, no
# netrc, no cookie jar and no environment (env -i). No redirect is
# followed. HTTPS alone, the certificate verified against the public name,
# which Kanidm's own origin certificate does not satisfy, so an answer by
# a LAN road fails closed. Ten seconds and 256 KiB an answer, 150 seconds
# a run. It prints states, counts, versions and redirect hosts; never a
# body, a cookie, a token, an account or an address.
#
# THE VERDICT is the line
#   READ — known <k>, unknown <u>, unread <r>, wrong <w>
# Exit 0 only when nothing is unread or wrong; exit 1 otherwise, the last
# line naming the facts. Exit 78 is a refusal: an argument, a list this
# does not accept, or a machine that is not boss-gcp.
#
# Pinned by crates/core/boss-testing/tests/check_kanidm_exposure_sh.rs.
set -uo pipefail

ME=check-kanidm-exposure
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LIST="$HERE/kanidm-exposure.json"
# shellcheck source=infra/lib/host-check.sh
. "$HERE/../lib/host-check.sh"
# jq_doc_file: on jq-1.6 `jq -e` passes an input carrying no document.
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

CONNECT_S=5
ANSWER_S=10
BODY_KIB=256
BUDGET_S=150
# RFC 7636's published example challenge. It proves nothing and is spent
# on nothing: no code is ever issued to this verb.
CHALLENGE=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }

[ $# -eq 0 ] || refuse "usage: check-kanidm-exposure.sh — the list in the tree is the whole question, and it takes nothing"
for tool in jq curl timeout awk sort find date; do
    command -v "$tool" > /dev/null 2>&1 || refuse "$tool is not on PATH — nothing can be read, and no evidence is not an answer"
done

WORK="$(mktemp -d)" || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# ---- the list, whole or not at all ------------------------------------
# Read once into $WORK, so what is asked is what was accepted.
cp -- "$LIST" "$WORK/list.json" || refuse "cannot read $LIST"
# By jq's OUTPUT, never its exit: silence is then a refusal (infra/lib/jq.sh).
# shellcheck disable=SC2016 # the $names are jq's
accepted="$(jq -r '
    def text($re): type == "string" and test("\\A" + $re + "\\z");
    def redirect: text("https?://[a-z0-9-]+(\\.[a-z0-9-]+)*(:[0-9]{1,5})?/[A-Za-z0-9/_.-]*");
    if type == "object"
        and (keys == ["backup_dir", "backup_stale_hours", "client", "control", "host",
                      "registered", "unregistered", "why"])
        and (.host | text("[a-z0-9-]+(\\.[a-z0-9-]+)+"))
        and (.client | text("[a-z0-9-]{1,48}"))
        and (.registered | type == "array" and length > 0 and all(.[]; redirect))
        and (.control | redirect and test("\\Ahttps://[a-z0-9-]+\\.invalid/"))
        and (.unregistered | type == "array" and length > 0 and all(.[];
                type == "object" and keys == ["id", "redirect"]
                and (.id | text("[a-z0-9-]{1,48}")) and (.redirect | redirect)))
        and ([.registered[], .control, .unregistered[].redirect] | length == (unique | length))
        and (.backup_dir | text("(/[A-Za-z0-9_-][A-Za-z0-9._-]*)+"))
        and (.backup_stale_hours | type == "number" and . == floor and . > 0 and . <= 168)
        and (.why | type == "string" and length > 0)
    then "accepted" else "malformed" end' "$WORK/list.json" 2> "$WORK/list.err")"
jq_doc_file "$WORK/list.json" && [ "$accepted" = accepted ] \
    || refuse "$LIST is not the closed list this verb asks: nothing was asked. $(tr '\n' ' ' < "$WORK/list.err" | cut -c1-200)"

get() { jq -r "$1" "$WORK/list.json"; }
HOST="$(get .host)" && CLIENT="$(get .client)" && DIR="$(get .backup_dir)" \
    && STALE="$(get .backup_stale_hours)" && CONTROL="$(get .control)" \
    && get '.registered[]' > "$WORK/registered" \
    && get '.unregistered[] | [.id, .redirect] | @tsv' > "$WORK/unregistered" \
    || refuse "the rows of $LIST would not read: nothing was asked"

# The two ways this reads a real machine: the network, and the backups. A
# test stands in for both; where either is the system's own, the machine
# must be boss-gcp, by the address it holds. The check's two overrides are
# for a first INSTALL on a new host, and a reading taken from another
# machine is not one, so neither is honoured here.
unset BOSS_FIRST_INSTALL_AS BOSS_HOST_CHECK_ESTATE
host_command curl
host_path backup_dir "$DIR" /var/backups/kanidm
host_check boss-gcp "$ME"

# ---- the report -------------------------------------------------------
known=0 unknown=0 unread=0 wrong=0
bad="" untold=""
fact() { # <KNOWN|UNKNOWN|UNREAD|WRONG> <name> <what was read>
    case "$1" in
        KNOWN) known=$((known + 1)) ;;
        UNKNOWN) unknown=$((unknown + 1)) untold="$untold, $2" ;;
        UNREAD) unread=$((unread + 1)) bad="$bad, $2 (not read)" ;;
        *) wrong=$((wrong + 1)) bad="$bad, $2 (wrong)" ;;
    esac
    echo "$ME: $1 — $2: $3"
}

# ---- one answer --------------------------------------------------------
# ask <path and query> — GET it of $HOST. Sets CODE, LOC (no query) and
# leaves the body and headers under $WORK; or sets WHY and returns 1.
ask() {
    local rc
    CODE="" LOC="" WHY=""
    rm -f -- "$WORK/body" "$WORK/head" "$WORK/meta"
    if [ "$SECONDS" -ge "$BUDGET_S" ]; then
        WHY="not asked, the run's ${BUDGET_S}s were spent"
        return 1
    fi
    # The kernel holds the size bound (a body of no declared length is cut
    # at the file, and curl fails on it).
    (
        ulimit -c 0 -f "$BODY_KIB" || exit 90
        exec env -i PATH="$PATH" LC_ALL=C timeout -k 2 "$((ANSWER_S + 3))" \
            curl -q -sS -4 --noproxy '*' --proto '=https' --max-redirs 0 \
            --connect-timeout "$CONNECT_S" --max-time "$ANSWER_S" \
            --max-filesize "$((BODY_KIB * 1024))" -A "$ME" \
            -o "$WORK/body" -D "$WORK/head" \
            -w '%{http_code}\n%{redirect_url}\n' \
            "https://$HOST$1"
    ) > "$WORK/meta" 2> /dev/null < /dev/null
    rc=$?
    # curl's own message can name an address, so its exit alone is kept.
    if [ "$rc" -ne 0 ]; then
        WHY="no whole answer (curl exit $rc, bounds ${ANSWER_S}s and ${BODY_KIB} KiB)"
        return 1
    fi
    { IFS= read -r CODE && IFS= read -r LOC; } < "$WORK/meta" \
        || { WHY="curl exited 0 and reported no answer"; return 1; }
    case "$CODE" in
        [1-5][0-9][0-9]) ;;
        *) WHY="curl exited 0 and reported no HTTP status"; return 1 ;;
    esac
    LOC="${LOC%%[?#]*}"
    [ -s "$WORK/head" ] || { WHY="the answer's headers were not kept"; return 1; }
}

# header <name> — its values, one per line, as the server sent them.
header() {
    awk -v want="$1:" 'tolower($1) == want { sub(/^[^:]*:[ \t]*/, ""); sub(/\r$/, ""); print }' "$WORK/head"
}

# ---- the version, off the document every sign-in discovers ---------------
AUTHORISE="" undiscovered=""
if ask "/oauth2/openid/$CLIENT/.well-known/openid-configuration"; then
    version="$(header x-kanidm-version)"
    if [[ "$version" =~ ^[0-9]{1,4}\.[0-9]{1,4}\.[0-9]{1,4}(-[0-9a-z.]{1,16})?$ ]]; then
        fact KNOWN version "Kanidm $version, off the x-kanidm-version header of the discovery document ($CODE)"
    else
        fact UNREAD version "the discovery document answered $CODE with no x-kanidm-version header of a version's shape"
    fi
    if [ "$CODE" = 200 ] && jq_doc_file "$WORK/body"; then
        # shellcheck disable=SC2016
        AUTHORISE="$(jq -r --arg host "$HOST" --arg client "$CLIENT" '
            if type == "object"
                and .issuer == "https://\($host)/oauth2/openid/\($client)"
                and (.authorization_endpoint | type == "string")
            then .authorization_endpoint | ltrimstr("https://\($host)") else "" end' "$WORK/body" 2> /dev/null)"
        [[ "$AUTHORISE" =~ ^/[A-Za-z0-9/_-]+$ ]] || AUTHORISE=""
    fi
    [ -n "$AUTHORISE" ] || undiscovered="the discovery document ($CODE) names no authorisation endpoint on this host for this client"
else
    undiscovered="the discovery document: $WHY"
    fact UNREAD version "$undiscovered"
fi

# ---- what no declared authority reads ------------------------------------
needs="Kanidm asks for a signed-in reader, the estate declares no Kanidm read credential, and placing one is David's act"
fact UNKNOWN credential-policy "whether every person's sign-in is passkey-only — $needs"
fact UNKNOWN lockout "which accounts are locked out, and the policy that locks them — $needs"
fact UNKNOWN recovery "whether a recovery or a credential reset is open — $needs"
fact UNKNOWN redirect-list "the whole list registered on the client — $needs; the redirects below are the ones the tree can name"

# ---- the redirects, by the answers they get ------------------------------
# begin <redirect> — the sign-in's first step. Sets SIG, what the answer
# is compared by, and AWAY, whether it sends the browser off the identity
# provider; or WHY and returns 1.
begin() {
    local uri
    SIG="" AWAY=""
    uri="$(jq -rn --arg u "$1" '$u | @uri')" && [ -n "$uri" ] \
        || { WHY="the redirect could not be encoded"; return 1; }
    ask "$AUTHORISE?response_type=code&client_id=$CLIENT&redirect_uri=$uri&scope=openid+email&state=$ME&code_challenge=$CHALLENGE&code_challenge_method=S256" \
        || return 1
    # Throttled, or the edge speaking for an origin that did not: whatever
    # redirect was asked about, this is not Kanidm's judgement of it.
    case "$CODE" in
        429 | 50[1-9] | 5[1-9][0-9])
            WHY="answered $CODE, which judges no redirect"
            return 1
            ;;
    esac
    # Cloudflare's own cookies come and go between one answer and the next.
    header set-cookie | awk -F= 'tolower($1) !~ /^(__cf|_cf|cf_)/ { print $1 }' | sort -u > "$WORK/cookies" \
        || { WHY="the answer's cookies could not be read"; return 1; }
    if [ -n "$LOC" ] && [ "${LOC#"https://$HOST/"}" = "$LOC" ]; then AWAY=1; fi
    SIG="$CODE|$LOC|$(tr '\n' ',' < "$WORK/cookies")"
}
host_of() { local h="${1#*://}"; printf '%s' "${h%%/*}"; }

# judge_redirects — sets STATE and SAID.
judge_redirects() {
    local no yes="" each id n=0 m=0 took="" unsure="" where=""
    STATE=UNREAD
    if [ -n "$undiscovered" ]; then SAID="$undiscovered"; return; fi
    if ! begin "$CONTROL"; then SAID="the control was not judged: $WHY"; return; fi
    # Refusing a redirect means not going there. An answer that does is an
    # open redirect, whatever it carries.
    if [ -n "$AWAY" ]; then STATE=WRONG SAID="the control, which nothing could register, is sent away from the identity provider"; return; fi
    no="$SIG"
    while IFS= read -r each <&3; do
        n=$((n + 1))
        if ! begin "$each"; then SAID="$(host_of "$each"), declared: $WHY"; return; fi
        if [ "$SIG" = "$no" ]; then
            SAID="$(host_of "$each"), declared, answers as the control does ($CODE): it is refused, or the two cannot be told apart"
            return
        fi
        # A sign-in that goes on is a page or a step of Kanidm's own; a
        # redirect to the callback would be an answer, not a question.
        case "$CODE" in 200 | 302 | 303 | 307) ;; *) SAID="$(host_of "$each"), declared, answered $CODE, which is no sign-in"; return ;; esac
        if [ -n "$AWAY" ]; then
            SAID="$(host_of "$each"), declared, was sent away from the identity provider before anyone signed in"
            return
        fi
        [ -n "$yes" ] || yes="$SIG"
        if [ "$SIG" != "$yes" ]; then SAID="the declared redirects are answered in different ways ($CODE for $(host_of "$each")), so none says what accepted looks like"; return; fi
        where="$where${where:+, }$(host_of "$each")"
    done 3< "$WORK/registered"
    while IFS=$'\t' read -r id each <&3; do
        m=$((m + 1))
        if ! begin "$each"; then unsure="$unsure, $id ($WHY)"
        elif [ -n "$AWAY" ] || [ "$SIG" = "$yes" ]; then took="$took, $id ($(host_of "$each"))"
        elif [ "$SIG" != "$no" ]; then unsure="$unsure, $id (answered $CODE, like neither)"
        fi
    done 3< "$WORK/unregistered"
    if [ "$n" -ne "$(wc -l < "$WORK/registered")" ] || [ "$m" -ne "$(wc -l < "$WORK/unregistered")" ] \
        || [ "$n" -eq 0 ] || [ "$m" -eq 0 ]; then
        SAID="$n declared and $m unregistered redirects were asked, which is not the list"
        return
    fi
    if [ -n "$took" ]; then
        STATE=WRONG SAID="ACCEPTED and not declared:${took#,}${unsure:+; not judged:${unsure#,}}"
    elif [ -n "$unsure" ]; then
        SAID="not judged:${unsure#,}"
    else
        STATE=KNOWN SAID="$n declared accepted ($where), and $m unregistered refused as the control is"
    fi
}
judge_redirects
fact "$STATE" redirects "$SAID"

# ---- the last backup -----------------------------------------------------
judge_backup() {
    local now newest count age
    STATE=UNREAD
    if [ -L "$DIR" ] || [ ! -d "$DIR" ]; then SAID="the directory the sidecar ships to is absent, or is not a directory"; return; fi
    # A shipment still arriving has a dotted name or no bytes yet.
    if ! find "$DIR" -xdev -maxdepth 2 -type f ! -name '.*' -size +0c -printf '%T@\n' > "$WORK/times" 2> /dev/null; then
        SAID="the directory the sidecar ships to could not be read whole"
        return
    fi
    read -r count newest < <(awk '{ t = int($1); if (t > m) m = t; n++ } END { printf "%.0f %.0f\n", n, m }' "$WORK/times")
    now="$(date +%s)"
    case "${count:-x}${newest:-x}${now:-x}" in *[!0-9]*) SAID="the file times could not be read"; return ;; esac
    if [ "$count" -eq 0 ]; then STATE=WRONG SAID="no backup file is where the tree says the sidecar ships them"; return; fi
    if [ "$newest" -gt $((now + 300)) ]; then SAID="the newest file's time is in the future, so it gives no age"; return; fi
    age=$(( now > newest ? (now - newest) / 3600 : 0 ))
    SAID="the newest of $count file(s) is $age hour(s) old by file time, bound $STALE; not opened, so this does not say it restores"
    if [ "$age" -gt "$STALE" ]; then STATE=WRONG; else STATE=KNOWN; fi
}
judge_backup
fact "$STATE" backup "$SAID"

[ $((known + unknown + unread + wrong)) -eq 7 ] || fail "a report of seven facts holds $((known + unknown + unread + wrong))"
echo "$ME: READ — known $known, unknown $unknown, unread $unread, wrong $wrong"
[ -z "$bad" ] || fail "not as declared, or not read:${bad#,}; UNKNOWN, so not judged:${untold#,}"
echo "$ME: UNKNOWN, so not judged and not a pass:${untold#,}"
