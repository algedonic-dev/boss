#!/usr/bin/env bash
# probe-front-door.sh — what the company's public names answer, read from
# OUTSIDE. The read-only ops verb `probe-front-door`, boss-gcp only; it
# takes nothing and changes nothing.
#
# WHY IT EXISTS (backlog 183d241d, row A1 of design 8b43be21, decided by
# David 2026-11-29). Cloudflare Access stands in front of every public
# name and is to come off `www`, then `boss`. Until this verb nothing in
# the estate had ever asked one of those names a question from the
# internet, so "the door is closed" was a belief, and a door opened by
# mistake would have been found by whoever walked in. This is the reading
# every other row of that design is proven by: run before an opening as
# the baseline, run after it, and run every day by the dispatcher rule
# probe-front-door-daily, whose watch alarms on any run but a clean one.
#
# IT IS NOT A SCANNER. It asks the closed list infra/gcp/front-door.json
# and nothing else: no argument, no host or path from a packet. A row is a
# host, a method (GET alone), a path, the status expected, and text that
# must NOT be in the answer. A list that is not exactly that shape is
# refused whole, before a name is resolved. An expected redirect is
# expected to be ACCESS'S — `https://<team>.cloudflareaccess.com/cdn-cgi/
# access/login/<the row's own host>` — because a bare 302 is also what
# the application's sign-in answers, and the two must never read alike.
#
# WHAT IT SENDS, AND HOW FAR. No credential: curl reads no curlrc, no
# netrc, no cookie jar and no environment (env -i), and the verb reads no
# file of the host but its own list. No redirect is followed. HTTPS alone,
# the certificate verified against the public name. Ten seconds and
# 256 KiB an answer, 240 seconds a run. The body is judged and discarded;
# a line prints the status, the address, the size and where a redirect
# points WITHOUT its query, which on an Access login carries a token.
#
# WHY THE ADDRESS IS JUDGED. boss-gcp holds a WireGuard address on the
# LAN, so a name that resolves to a LAN or tunnel address here would be
# asked from the INSIDE and answer as if from the outside. Every IPv4
# address the name resolves to must be public; the one asked is pinned
# (`--resolve`), never resolved a second time, printed, and compared with
# the address curl says it spoke to.
#
# THE CONTROL. The list's `control` is a real row with ONE expectation
# deliberately wrong: a status no front door answers. It goes through the
# same ask and the same judge, and the run FAILS unless the judge reports
# it, for that reason. A judge that cannot see a wrong answer reads every
# front door as closed.
#
# THE VERDICT is the line
#   READ — rows <n>, wrong <w>, unanswered <u>, control_reported <0|1>
# printed whenever the list was asked. Exit 0 only when every row was
# answered as expected and the control was reported; otherwise exit 1 and
# the last line names the rows. NO EVIDENCE IS NOT A PASS: a name that does
# not resolve, an answer that did not arrive whole, a row the run's time
# did not reach are `unanswered`, and unanswered fails. Exit 78 is a
# refusal: an argument, a list this does not accept, or a machine that is
# not boss-gcp — a pod on the LAN is not the outside, and asking from one
# would record an inside answer under this name.
#
# Pinned by crates/core/boss-testing/tests/probe_front_door_sh.rs.
set -uo pipefail

ME=probe-front-door
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LIST="$HERE/front-door.json"
# shellcheck source=infra/lib/host-check.sh
. "$HERE/../lib/host-check.sh"
# jq_doc_file: on jq-1.6 `jq -e` passes an input carrying no document.
# shellcheck source=infra/lib/jq.sh
. "$HERE/../lib/jq.sh"

CONNECT_S=5
ANSWER_S=10
BODY_KIB=256
BUDGET_S=240

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }

[ $# -eq 0 ] || refuse "usage: probe-front-door.sh — the list in the tree is the whole question, and it takes nothing"
for tool in jq curl getent timeout awk sort sha256sum; do
    command -v "$tool" > /dev/null 2>&1 || refuse "$tool is not on PATH — the front door cannot be read, and no evidence is not an answer"
done

# The two commands that reach the network. A test stands in for both; on
# any machine where either is the system's own, the machine must be
# boss-gcp, by the address it holds. The check's two overrides are for a
# first INSTALL on a new host; a reading taken from another machine is not
# one, so neither is honoured here.
unset BOSS_FIRST_INSTALL_AS BOSS_HOST_CHECK_ESTATE
host_command curl
host_command getent
host_check boss-gcp "$ME"

WORK="$(mktemp -d)" || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT

# ---- the list, whole or not at all ------------------------------------
# Read once into $WORK, so what is judged is what was accepted.
cp -- "$LIST" "$WORK/list.json" || refuse "cannot read $LIST"
# By jq's OUTPUT, never its exit: silence is then a refusal (infra/lib/jq.sh).
# shellcheck disable=SC2016 # the $names are jq's
accepted="$(jq -r '
    def text($re): type == "string" and test("\\A" + $re + "\\z");
    def asked:
        type == "object"
        and (keys == ["absent", "access_login", "host", "id", "method", "path", "status", "why"])
        and (.id | text("[a-z0-9-]{1,48}"))
        and (.host | text("[a-z0-9-]+(\\.[a-z0-9-]+)+"))
        and .method == "GET"
        and (.path | text("/[A-Za-z0-9/_.-]*"))
        and (.status | type == "number" and . == floor and . >= 100 and . <= 599)
        and (.access_login | type == "boolean")
        and (.absent | type == "array" and length > 0 and all(.[]; text("[ -~]{4,120}")))
        and (.why | type == "string" and length > 0);
    # A redirect nobody says whose is no expectation: the application
    # redirects to its own sign-in too.
    def row: asked and (if .status >= 300 and .status <= 399
                        then .status == 302 and .access_login
                        else .access_login | not end);
    if (type == "object")
        and (keys == ["control", "rows", "why"])
        and (.rows | type == "array" and length > 0 and all(.[]; row))
        and (.control | asked)
        and ([.rows[].id, .control.id] | length == (unique | length))
    then "accepted" else "malformed" end' "$WORK/list.json" 2> "$WORK/list.err")"
jq_doc_file "$WORK/list.json" && [ "$accepted" = accepted ] \
    || refuse "$LIST is not the closed list this verb asks (host, method GET, path, status, access_login, absent; a redirect is Access's or nothing; ids differ): nothing was asked. $(tr '\n' ' ' < "$WORK/list.err" | cut -c1-200)"

total="$(jq -r '.rows | length' "$WORK/list.json")"
case "${total:-empty}" in
    empty | *[!0-9]*) refuse "the rows of $LIST could not be counted: nothing was asked" ;;
esac
digest="$(sha256sum < "$WORK/list.json")" || fail "the list could not be hashed"
echo "$ME: asking $total row(s) and the control of front-door.json sha256 ${digest%% *} at $(date -u +%Y-%m-%dT%H:%M:%SZ)"

# ---- one address, public ----------------------------------------------
# public_v4 <dotted quad> — true only for an address the internet routes.
# Everything private, shared, link-local, loopback, test, benchmark,
# multicast or reserved is not, and neither is anything that is not a quad.
public_v4() {
    local a b c d
    [[ "$1" =~ ^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})$ ]] || return 1
    a=${BASH_REMATCH[1]} b=${BASH_REMATCH[2]} c=${BASH_REMATCH[3]} d=${BASH_REMATCH[4]}
    [ "$a" -le 255 ] && [ "$b" -le 255 ] && [ "$c" -le 255 ] && [ "$d" -le 255 ] || return 1
    case "$a" in
        0 | 10 | 127) return 1 ;;
        100) [ "$b" -lt 64 ] || [ "$b" -gt 127 ] || return 1 ;;
        169) [ "$b" -ne 254 ] || return 1 ;;
        172) [ "$b" -lt 16 ] || [ "$b" -gt 31 ] || return 1 ;;
        192)
            [ "$b" -ne 168 ] || return 1
            { [ "$b" -ne 0 ] || { [ "$c" -ne 0 ] && [ "$c" -ne 2 ]; }; } || return 1
            { [ "$b" -ne 88 ] || [ "$c" -ne 99 ]; } || return 1
            ;;
        198)
            [ "$b" -ne 18 ] && [ "$b" -ne 19 ] || return 1
            { [ "$b" -ne 51 ] || [ "$c" -ne 100 ]; } || return 1
            ;;
        203) { [ "$b" -ne 0 ] || [ "$c" -ne 113 ]; } || return 1 ;;
    esac
    [ "$a" -lt 224 ]
}

# resolve <host> — sets ADDR, or WHY and returns 1. Every address the name
# has must be public: one that is not is a road that is not the outside.
resolve() {
    local each rc
    ADDR="" WHY=""
    env -i PATH="$PATH" LC_ALL=C timeout -k 2 "$CONNECT_S" getent ahostsv4 "$1" \
        > "$WORK/dns" 2> "$WORK/dns.err"
    rc=$?
    if [ "$rc" -ne 0 ]; then
        WHY="the name did not resolve (getent exit $rc)"
        return 1
    fi
    if ! awk '{ print $1 }' "$WORK/dns" > "$WORK/addrs.raw" \
        || ! LC_ALL=C sort -u -o "$WORK/addrs" "$WORK/addrs.raw"; then
        WHY="the name's addresses could not be read"
        return 1
    fi
    while IFS= read -r each; do
        if ! public_v4 "$each"; then
            ADDR=""
            WHY="refused, nothing sent: $1 resolves here to $(printf '%s' "$each" | tr -cd '[:print:]' | cut -c1-60), which is not a public address, so the answer would not be from outside"
            return 1
        fi
        [ -n "$ADDR" ] || ADDR="$each"
    done < "$WORK/addrs"
    [ -n "$ADDR" ] || { WHY="the name resolved to no IPv4 address"; return 1; }
}

# ---- one answer --------------------------------------------------------
# ask <host> <path> — GET it at $ADDR. Sets CODE, LOC and leaves the body
# and headers under $WORK; or sets WHY and returns 1.
ask() {
    local rc spoke
    CODE="" LOC="" WHY=""
    rm -f -- "$WORK/body" "$WORK/head" "$WORK/meta"
    # The kernel holds the size bound (a body of no declared length is cut
    # at the file, and curl fails on it); --max-filesize refuses a declared
    # one before it is sent.
    (
        ulimit -c 0 -f "$BODY_KIB" || exit 90
        exec env -i PATH="$PATH" LC_ALL=C timeout -k 2 "$((ANSWER_S + 3))" \
            curl -q -sS -4 --noproxy '*' --proto '=https' --max-redirs 0 \
            --connect-timeout "$CONNECT_S" --max-time "$ANSWER_S" \
            --max-filesize "$((BODY_KIB * 1024))" \
            --resolve "$1:443:$ADDR" -A "$ME" \
            -o "$WORK/body" -D "$WORK/head" \
            -w '%{http_code}\n%{remote_ip}\n%{redirect_url}\n' \
            "https://$1$2"
    ) > "$WORK/meta" 2> "$WORK/curl.err" < /dev/null
    rc=$?
    if [ "$rc" -ne 0 ]; then
        WHY="no whole answer from $ADDR (curl exit $rc, bounds ${ANSWER_S}s and ${BODY_KIB} KiB): $(head -c 400 "$WORK/curl.err" | tr -cd '[:print:]' | cut -c1-160)"
        return 1
    fi
    { IFS= read -r CODE && IFS= read -r spoke && IFS= read -r LOC; } < "$WORK/meta" \
        || { WHY="curl exited 0 and reported no answer"; return 1; }
    case "$CODE" in
        [1-5][0-9][0-9]) ;;
        *) WHY="curl exited 0 and reported no HTTP status"; return 1 ;;
    esac
    if [ "$spoke" != "$ADDR" ]; then
        WHY="asked $ADDR and the answer came from another address"
        return 1
    fi
    # An answer with no body leaves no file; an absent one is the empty
    # body it is, and an unreadable one is not.
    [ -e "$WORK/body" ] || : > "$WORK/body" || { WHY="the body could not be kept"; return 1; }
    [ -s "$WORK/head" ] || { WHY="the answer's headers were not kept"; return 1; }
}

# judge <row index or control> <host> <status> <access_login> — the one
# judge, for a row and for the control. Sets WRONG (empty when the answer
# is as expected) and WRONG_IN (status|location|encoding|text); returns 1
# when the answer could not be read.
judge() {
    local n rc mark bare
    WRONG="" WRONG_IN=""
    if [ "$CODE" != "$3" ]; then
        WRONG_IN=status WRONG="answered $CODE, expected $3"
        return 0
    fi
    if [ "$4" = true ]; then
        bare="${LOC%%[?#]*}"
        if ! [[ "$bare" =~ ^https://[a-z0-9-]+\.cloudflareaccess\.com/cdn-cgi/access/login/([a-z0-9.-]+)$ ]] \
            || [ "${BASH_REMATCH[1]}" != "$2" ]; then
            WRONG_IN=location WRONG="the redirect is not Access's login for $2"
            return 0
        fi
    fi
    # Text inside an encoded body is not there to be found.
    awk 'tolower($0) ~ /^content-encoding:/ && tolower($2) !~ /^identity/ { print "encoded" }' \
        "$WORK/head" > "$WORK/encoded" || { WHY="the answer's headers could not be read"; return 1; }
    if [ -s "$WORK/encoded" ]; then
        WRONG_IN=encoding WRONG="the body is encoded, so the text that must be absent cannot be looked for"
        return 0
    fi
    n=0
    while IFS= read -r mark; do
        n=$((n + 1))
        LC_ALL=C grep -a -F -q -e "$mark" "$WORK/body"
        rc=$?
        case "$rc" in
            1) ;;
            0) WRONG_IN=text WRONG="the answer contains '$mark', which must be absent"; return 0 ;;
            *) WHY="the body could not be searched (grep exit $rc)"; return 1 ;;
        esac
    done < "$WORK/absent.$1"
    [ "$n" -gt 0 ] || { WHY="no text to look for was read off the list"; return 1; }
}

# One line of what was seen, with nothing of the body and no query.
seen() {
    local to=""
    [ -z "$LOC" ] || to=" -> $(printf '%s' "${LOC%%[?#]*}" | tr -cd '[:print:]' | cut -c1-140)"
    printf '%s from %s, %s body bytes%s' "$CODE" "$ADDR" "$(wc -c < "$WORK/body")" "$to"
}

# read_row <row index or control> <host> <path> <status> <access_login> —
# sets GOT to ok, wrong or unanswered, with WRONG / WHY saying why.
read_row() {
    GOT=unanswered
    if [ "$SECONDS" -ge "$BUDGET_S" ]; then
        WHY="not asked: the run's ${BUDGET_S}s were spent"
        return
    fi
    resolve "$2" && ask "$2" "$3" && judge "$1" "$2" "$4" "$5" || return
    if [ -z "$WRONG" ]; then GOT=ok; else GOT=wrong; fi
}

# ---- every row, then the control ----------------------------------------
# shellcheck disable=SC2016
jq -r '(.rows | to_entries[] | [(.key | tostring), .value]), ["control", .control]
       | [.[0], .[1].id, .[1].host, .[1].path, (.[1].status | tostring), (.[1].access_login | tostring)]
       | @tsv' "$WORK/list.json" > "$WORK/asks" 2> "$WORK/list.err" \
    || fail "the rows of $LIST would not read: $(tr '\n' ' ' < "$WORK/list.err" | cut -c1-200)"

asked=0 wrong=0 unanswered=0 control=0
bad=""
while IFS=$'\t' read -r key id host path status login <&3; do
    if [ "$key" = control ]; then filter='.control'; else filter=".rows[$key]"; fi
    jq -r "$filter.absent[]" "$WORK/list.json" > "$WORK/absent.$key" \
        || fail "row $id's text would not read off $LIST"
    read_row "$key" "$host" "$path" "$status" "$login"
    if [ "$key" = control ]; then
        case "$GOT:${WRONG_IN:-}" in
            wrong:status)
                control=1
                echo "$ME: CONTROL reported, as it must be — $id GET $host$path: $WRONG ($(seen))"
                ;;
            wrong:*) echo "$ME: CONTROL NOT PROVEN — $id GET $host$path was reported for another reason: $WRONG ($(seen))" ;;
            ok:*) echo "$ME: CONTROL MISSED — $id GET $host$path expects a status nothing answers, and the judge passed it ($(seen))" ;;
            *) echo "$ME: CONTROL NOT PROVEN — $id GET $host$path: $WHY" ;;
        esac
        continue
    fi
    asked=$((asked + 1))
    case "$GOT" in
        ok) echo "$ME: ok — $id GET $host$path: $(seen)" ;;
        wrong)
            wrong=$((wrong + 1)) bad="$bad, $id ($WRONG)"
            echo "$ME: WRONG — $id GET $host$path: $WRONG ($(seen))"
            ;;
        *)
            unanswered=$((unanswered + 1)) bad="$bad, $id (no answer)"
            echo "$ME: UNANSWERED — $id GET $host$path: $WHY"
            ;;
    esac
done 3< "$WORK/asks"

# A loop that ended early asked fewer rows than the list holds, and a
# count nobody compared would call that clean.
[ "$asked" -eq "$total" ] || fail "$asked of $total row(s) were asked"
echo "$ME: READ — rows $asked, wrong $wrong, unanswered $unanswered, control_reported $control"
[ "$control" -eq 1 ] || bad="$bad, the control was not reported as a wrong answer"
[ -z "$bad" ] || fail "the front door does not read as declared:${bad#,}"
