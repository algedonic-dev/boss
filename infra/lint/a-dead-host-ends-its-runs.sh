#!/usr/bin/env bash
# a-dead-host-ends-its-runs.sh — an agent-run whose host pod is gone or
# terminal is ended `died` by the cluster observer on its next pass,
# from the pod state Kubernetes already holds, instead of four hours
# later by the silence clock.
#
# WHY (backlog 5d1b64b3). On 2026-09-23 two dev pod rolls, at 18:30Z and
# 18:52Z, killed eleven dispatched runs. All eleven still read
# `building` at 19:30Z and held eleven of the twelve run slots the claim
# door enforces, so dispatch was starved until the four-hour clock
# (agent-run-dies-when-building-is-silent) reached them. Every run
# records its `host` — the dev pod its builder ran on — and one of those
# pods, boss-dev-bc5b956bf-wvsrg, was still LISTED, Failed/Evicted, which
# is why "the pod object exists" is not the test: a terminal pod's
# containers never run again.
#
# The actor with both halves is the cluster observer (kubectl, a
# ServiceAccount, a signed write every fifteen minutes) — the same one
# that settles a dead gate runner (a-dead-runner-is-settled-by-its-
# observer.sh, whose extraction this reuses byte for byte). This check
# RUNS the observer's inline shell under stub `kubectl` and `curl` and
# asserts:
#
#   1. a run whose host pod is Failed (evicted) is ended: `building`
#      completed with `result = died` and a `host_gone` object naming the
#      host and what was seen — those keys alone through the step merge
#      door, then a PUT carrying the status alone (backlog e39a9d2a);
#   2. a run whose host pod is ABSENT, and whose name this namespace's
#      Deployment generates, is ended the same way;
#   3. a run on a Running pod is untouched, and so is a run whose host is
#      not a name this namespace could ever hold (a workstation) —
#      absence from boss-dev says nothing about a machine it never held;
#   4. a run with an OPEN or GREEN gate-run naming it is untouched, and
#      the gate-run is named on stdout: the runner Job is in the cluster,
#      not on the dead pod, so that verdict still ends the run. A run
#      whose only gate is red IS ended — nobody is left to repair it;
#   5. a run whose `building` already completed is untouched, and so is
#      one whose gate-run read answered NOTHING — silence is not "no gate";
#   5a. every request the pass sends is one the jobs API ANSWERS: the stub
#      refuses a nested `metadata=` document 400 as the server does, and a
#      gate whose submission names the run is found by the census of
#      submitted gate-runs (`metadata_has=`, read once a pass) — red, it
#      ends the run; open, it does not. A census refused, cut short,
#      silent, unpicked or carrying an unreadable submission, and a stamp
#      and submission that disagree, end NO run (backlog d792f11f);
#   6. BEST-EFFORT: when the pods read is refused the observation still
#      posts, the observer exits 0, nothing is written, and the refusal
#      is spoken with the server's reason;
#   7. the RBAC the read depends on is granted in the same file — a
#      namespaced Role on core pods in the dev namespace — because a read
#      the Role does not grant is denied at run time and reads as "no
#      dead hosts", the silent-absence class this exists to end.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
manifest="$here/../cluster/manifests/boss-estate-observe.yaml"
[[ -f "$manifest" ]] || { echo "a-dead-host-ends-its-runs: missing $manifest" >&2; exit 1; }
command -v jq >/dev/null 2>&1 || { echo "a-dead-host-ends-its-runs: no jq — the observer is sh + jq, so this check cannot run without it" >&2; exit 1; }
# `jq -e` over NO document exits 0 on jq-1.6 (backlog d96e38ab), so every
# `jq -e` here, the curl stub's included, asks jq_doc_* first.
# shellcheck source=infra/lib/jq.sh
. "$here/../lib/jq.sh" || exit 3

fail() { echo "a-dead-host-ends-its-runs: FAIL — $*" >&2; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
# NO MACHINE TOKEN IN REACH of the script this runs (backlog 066a7613).
# The observer sources the estate's token reader when its pod holds one,
# and a lint's answer must not depend on what the box it runs on holds
# (a-lint-sources-a-header-lib-only-hermetic.sh; the 2026-10-01 incident).
# The token states are a-manifest-sender-presents-the-machine-token.sh's.
mkdir -p "$tmp/no-machine-token"
# Exercise the pod's real init argv before the settlement fixtures: a fourth
# sh -c argument is $0, not another script (e194, review 0f71a3b9).
python3 - "$manifest" "$here/../lib" "$tmp" <<'PY' || exit 1
import pathlib
import shutil
import subprocess
import sys

manifest, libraries, fixture = map(pathlib.Path, sys.argv[1:])
section = manifest.read_text().split('            - name: reader\n', 1)[1].split('              securityContext:', 1)[0]
lines = section.split('              command:\n', 1)[1].splitlines()
assert all(line.startswith('                - ') for line in lines), 'unreadable reader init argv'
argv = [line[len('                - '):] for line in lines]
source, target = fixture / 'image-lib', fixture / 'reader'
source.mkdir()
target.mkdir()
names = ['secret-header.sh', 'jobs-pages.sh', 'immutable-metadata.jq']
for name in names:
    shutil.copyfile(libraries / name, source / name)
actual = [arg.replace('/usr/local/bin/lib', str(source)).replace('/reader/', str(target) + '/') for arg in argv]
result = subprocess.run(actual, capture_output=True, text=True)
assert result.returncode == 0, (result.stdout, result.stderr)
assert sorted(path.name for path in target.iterdir()) == sorted(names), (
    'reader init did not install every library', argv, result.stdout, result.stderr,
    sorted(path.name for path in target.iterdir()))
for name in names:
    assert (target / name).read_bytes() == (libraries / name).read_bytes(), name
# Both failures remain best-effort and speak their existing reason, so the
# observer can still report even when its image lacks either dependency.
for name in names:
    (source / name).unlink()
result = subprocess.run(actual, capture_output=True, text=True)
assert result.returncode == 0, (result.stdout, result.stderr)
assert 'reader - the copy failed, so this pass sends no machine token' in result.stdout
assert 'gate readers unavailable - dead-host settlement will refuse' in result.stdout
print('reader init: actual manifest argv installed all three exact libraries into an empty volume; missing-source messages remain best-effort')
PY
export BOSS_GATE_READERS="$tmp/reader"
export BOSS_MACHINE_TOKEN_DIR="$tmp/no-machine-token" BOSS_SOR_ENV="$tmp/no-sor.env" BOSS_OBSERVE_READER="$tmp/no-reader.sh"
unset BOSS_JOBS_URL BOSS_MACHINE_TOKEN_HOSTS RUNTIME_DIRECTORY

# ----- 7: the grant, read from the same file -------------------------
grep -qE '^\s*resources:\s*\[pods\]' "$manifest" \
    || fail "no Role grants pods — the observer's read of the dev pods would be Forbidden and every dead host would read as none"

# ----- extract the observer's shell out of the block scalar -----
awk '
    { match($0, /^ */); ind = RLENGTH; body = substr($0, ind + 1) }
    ind == 14 && body == "args:"          { inargs = 1; next }
    inargs && ind == 16 && body == "- |"  { inblock = 1; inargs = 0; next }
    inblock {
        if ($0 ~ /^[ \t]*$/) { print ""; next }
        if (ind < 18) { inblock = 0; next }
        print substr($0, 19)
    }
' "$manifest" >"$tmp/observe.sh"
[[ -s "$tmp/observe.sh" ]] || fail "could not extract the args: block scalar from $manifest (indentation changed?)"
grep -q 'estate/observation' "$tmp/observe.sh" \
    || fail "the extracted block does not post an observation — the scraper found the wrong block"

# ----- fixtures ------------------------------------------------------
cat >"$tmp/nodes.json" <<'JSON'
{"items":[
 {"metadata":{"name":"w-1","labels":{"boss.dev/purpose":"build"}},
  "status":{"addresses":[{"type":"InternalIP","address":"10.20.0.21"}],
            "capacity":{"cpu":"32","memory":"131497404Ki","ephemeral-storage":"974168604Ki"},
            "conditions":[{"type":"Ready","status":"True"}]}}
]}
JSON
printf '{"node":{"nodeName":"w-1","fs":{"availableBytes":418759086080,"capacityBytes":997807714304}}}\n' \
    >"$tmp/stats-w-1.json"
printf '{"items":[]}\n' >"$tmp/gate-jobs.json"

# The dev namespace as `kubectl get pods -n boss-dev -o json` showed it
# on 2026-09-23: the live pod, the evicted one still listed, and a gate
# runner's pod (no pod-template-hash — a Job's, not a Deployment's).
cat >"$tmp/pods.json" <<'JSON'
{"items":[
 {"metadata":{"name":"boss-dev-7889cd5f98-hnl2n","labels":{"app":"boss-dev","pod-template-hash":"7889cd5f98"}},
  "status":{"phase":"Running"}},
 {"metadata":{"name":"boss-dev-bc5b956bf-wvsrg","labels":{"app":"boss-dev","pod-template-hash":"bc5b956bf"}},
  "status":{"phase":"Failed","reason":"Evicted"}},
 {"metadata":{"name":"gate-feat-a-car-closes-ev-w5pcr-nhxrq","labels":{"app":"gate-runner","job-name":"gate-feat-a-car-closes-ev-w5pcr"}},
  "status":{"phase":"Succeeded"}}
]}
JSON

EVICTED=97574695-0000-4000-8000-000000000001
GONE=330c3f6b-0000-4000-8000-000000000002
LIVE=87a91232-0000-4000-8000-000000000003
ELSEWHERE=11111111-0000-4000-8000-000000000004
GATING=22222222-0000-4000-8000-000000000005
GREEN=33333333-0000-4000-8000-000000000006
RED=44444444-0000-4000-8000-000000000007
REPORTING=55555555-0000-4000-8000-000000000008
SILENT=66666666-0000-4000-8000-000000000009
# Gated the way every gate since #1206 is: the flat stamp AND the
# immutable submission both name the run (1,406 of 1,458 submitted
# gate-runs on 2026-11-20). A red one ends its run; an open one does not.
MODERN_RED=77777777-0000-4000-8000-00000000000a
MODERN_OPEN=88888888-0000-4000-8000-00000000000b
# A run no gate names, whose submitted census still holds other runs'.
FOREIGN=99999999-0000-4000-8000-00000000000c

# A run as GET /api/jobs?kind=agent-run&status=open lists it: its host,
# and the four steps that matter here. `building` carries the metadata a
# live run's step does, so the write can be checked for keeping it.
run() { # id host building-status
    printf '{"id":"%s","kind":"agent-run","status":"open","metadata":{"host":"%s","packet":"5d1b64b3"},
      "steps":[{"id":"%s-c","spec_slug":"claimed","status":"completed","metadata":{}},
               {"id":"%s-b","spec_slug":"briefed","status":"completed","metadata":{"prompt_bytes":"33171"}},
               {"id":"%s-u","spec_slug":"building","status":"%s","metadata":{"authority_role":"platform-admin"}},
               {"id":"%s-r","spec_slug":"reported","status":"%s","metadata":{"authority_role":"platform-admin"}}]}' \
        "$1" "$2" "${1:0:8}" "${1:0:8}" "${1:0:8}" "$3" "${1:0:8}" "$([[ $3 == completed ]] && echo ready || echo pending)"
}
{
    printf '{"total":11,"limit":200,"offset":0,"data":['
    run "$EVICTED"   boss-dev-bc5b956bf-wvsrg  ready;     printf ','
    run "$GONE"      boss-dev-bc5b956bf-lx2cw  ready;     printf ','
    run "$LIVE"      boss-dev-7889cd5f98-hnl2n active;    printf ','
    run "$ELSEWHERE" davids-mbp.local          ready;     printf ','
    run "$GATING"    boss-dev-859b7899cc-wf8hk ready;     printf ','
    run "$GREEN"     boss-dev-859b7899cc-wf8hk ready;     printf ','
    run "$RED"       boss-dev-859b7899cc-wf8hk ready;     printf ','
    run "$REPORTING" boss-dev-bc5b956bf-lx2cw  completed; printf ','
    run "$SILENT"    boss-dev-bc5b956bf-lx2cw  ready;     printf ','
    run "$MODERN_RED"  boss-dev-bc5b956bf-lx2cw ready;    printf ','
    run "$MODERN_OPEN" boss-dev-bc5b956bf-lx2cw ready
    printf ']}\n'
} >"$tmp/runs.json"
[[ "$(jq -r '.data | length' "$tmp/runs.json" 2>/dev/null)" == 11 ]] || fail "the runs fixture does not parse"

gate() { # id status verdict
    printf '{"id":"%s","kind":"gate-run","status":"%s","metadata":{},
      "steps":[{"id":"%s-v","kind":"gate-verdict","status":"%s","metadata":{%s}}]}' \
        "$1" "$2" "${1:0:8}" "$([[ -n $3 ]] && echo completed || echo ready)" "$([[ -n $3 ]] && printf '"verdict":"%s"' "$3")"
}
printf '{"total":1,"data":[%s]}\n' "$(gate aaaaaaaa-0000-4000-8000-00000000000a open '')"     >"$tmp/gates-$GATING.json"
printf '{"total":1,"data":[%s]}\n' "$(gate bbbbbbbb-0000-4000-8000-00000000000b closed green)" >"$tmp/gates-$GREEN.json"
printf '{"total":1,"data":[%s]}\n' "$(gate cccccccc-0000-4000-8000-00000000000c closed failed)" >"$tmp/gates-$RED.json"
for fixture_run in "$GATING" "$GREEN" "$RED"; do
    jq --arg run "$fixture_run" '.data[].metadata.agent_run = $run' "$tmp/gates-$fixture_run.json" >"$tmp/gate-with-edge.json"
    mv "$tmp/gate-with-edge.json" "$tmp/gates-$fixture_run.json"
done
# A gate-run read that answers NOTHING — a 200 with no body. jq-1.6 reads
# silence as a pass under -e, and here that would mean "no gate owns this
# run" and end a live one (backlog d96e38ab).
: >"$tmp/gates-$SILENT.empty"
# submitted RUN [RECORDED [BOUND]] — a gate-run (on stdin) as the gate has
# filed one since #1206: the flat stamp names RUN, the recorded submission
# names RECORDED (default RUN) and the copy the server bound immutable
# names BOUND (default RECORDED). "-" leaves the bound copy out.
submitted() {
    local flat="$1" recorded="${2:-$1}" bound="${3:-${2:-$1}}"
    jq --arg flat "$flat" --arg recorded "$recorded" --arg bound "$bound" '
        .metadata.agent_run = $flat
        | .metadata.gate_submission = {contract_version: 1, source: {agent_run: $recorded}}
        | if $bound == "-" then . else .metadata._immutable_metadata = {gate_submission: {contract_version: 1, source: {agent_run: $bound}}} end'
}
modern_red=$(gate dddd0001-0000-4000-8000-00000000000a closed failed | submitted "$MODERN_RED")
modern_open=$(gate dddd0002-0000-4000-8000-00000000000b open '' | submitted "$MODERN_OPEN")
foreign_open=$(gate dddd0003-0000-4000-8000-00000000000c open '' | submitted "$FOREIGN")
# An operator's gate: submitted, naming no run at all (52 on 2026-11-20).
operator_gate=$(gate dddd0004-0000-4000-8000-00000000000d closed failed | jq '
    .metadata.gate_submission = {contract_version: 1, source: {branch: "fix/x"}}
    | .metadata.branch = "fix/x" | .metadata._immutable_metadata = {gate_submission: .metadata.gate_submission}')
printf '{"total":1,"data":[%s]}\n' "$modern_red"  >"$tmp/gates-$MODERN_RED.json"
printf '{"total":1,"data":[%s]}\n' "$modern_open" >"$tmp/gates-$MODERN_OPEN.json"
printf '[%s,%s,%s,%s]\n' "$modern_red" "$modern_open" "$foreign_open" "$operator_gate" >"$tmp/submitted.json"
jq_doc_file "$tmp/submitted.json" && jq -e 'length == 4' "$tmp/submitted.json" >/dev/null || fail "the submitted census fixture does not parse"

# ----- stubs -----
mkdir -p "$tmp/bin"
cat >"$tmp/bin/kubectl" <<'STUB'
#!/usr/bin/env bash
if [[ "${1:-}" == "get" && "${2:-}" == "nodes" ]]; then cat "$FIXTURES/nodes.json"; exit 0; fi
if [[ "${1:-}" == "get" && "${2:-}" == "--raw" ]]; then
    node="${3#/api/v1/nodes/}"; node="${node%%/*}"
    cat "$FIXTURES/stats-$node.json"; exit 0
fi
if [[ "${1:-}" == "get" && "${2:-}" == "jobs" ]]; then cat "$FIXTURES/gate-jobs.json"; exit 0; fi
if [[ "${1:-}" == "get" && "${2:-}" == "pods" ]]; then
    if [[ -n "${PODS_FORBIDDEN:-}" ]]; then
        echo 'Error from server (Forbidden): pods is forbidden: User "system:serviceaccount:boss:estate-observer" cannot list resource "pods" in API group "" in the namespace "boss-dev"' >&2
        exit 1
    fi
    # Scoped to the dev namespace: the grant is namespaced, and a read of
    # the observer's own namespace would find no dev pod at all.
    [[ " $* " == *" -n boss-dev "* ]] || { echo "kubectl stub: pods read is not in the dev namespace: $*" >&2; exit 98; }
    cat "$FIXTURES/pods.json"; exit 0
fi
echo "kubectl stub: unexpected args: $*" >&2
exit 99
STUB
# THE STUB REFUSES WHAT THE SERVER REFUSES (backlog d792f11f). Until
# 2026-11-20 it answered any gate-run URL naming gate_submission with a
# fixture at 200, and the server it modelled did not exist: the jobs API
# refuses a nested `metadata=` document 400
# (boss_jobs::metadata_containment), so the observer's canonical read
# failed on every live pass for 35 days while this check passed. Now a
# `metadata=` that is not a flat object of string values, and a repeated
# parameter (the server's `duplicate field`), answer 400 — through `-f`
# as curl's exit 22 — and every refusal is logged to $REFUSED, which a
# clean pass must leave empty. The census (`metadata_has=`) is answered
# from $FIXTURES/submitted.json by the server's own rules: the key, the
# page, slim steps unless `full=true`, and `pick=` as `picked`, whose
# path walk here is a plain one (the server's also tries dotted keys and
# JSON inside strings, which no fixture spells).
cat >"$tmp/bin/curl" <<'STUB'
#!/usr/bin/env bash
method=GET; url=""; body=""; prev=""; want_code=""; fail=""
for a in "$@"; do
    case "$prev" in
        -X) method="$a" ;;
        --data-binary) if [[ "$a" == @* ]]; then body="$(tr '\n' ' ' <"${a#@}")"; else body="${a//$'\n'/ }"; fi ;;
        -w) want_code=1 ;;
    esac
    case "$prev:$a" in
        -[HXwmo]:*|--data-binary:*) ;;
        *:--fail) fail=1 ;;
        *:--*) ;;
        *:-*f*) fail=1 ;;
    esac
    [[ "$a" == http* ]] && url="$a"
    prev="$a"
done
printf '%s\t%s\t%s\n' "$method" "$url" "$body" >>"$LOG"
refuse() { # code reason
    printf '%s\t%s\t%s\n' "$1" "$url" "$2" >>"$REFUSED"
    if [[ -n "$fail" ]]; then echo "curl: (22) The requested URL returned error: $1" >&2; exit 22; fi
    printf '%s' "$2"; [[ -n "$want_code" ]] && printf '\n%s' "$1"
    exit 0
}
query="${url#*\?}"; [[ "$query" == "$url" ]] && query=""
param() { # name -> its url-decoded value; 1 when absent
    local kv v IFS='&'
    for kv in $query; do
        [[ "${kv%%=*}" == "$1" ]] || continue
        v="${kv#*=}"; printf '%b' "${v//%/\\x}"; return 0
    done
    return 1
}
repeated=$(tr '&' '\n' <<<"$query" | cut -d= -f1 | sort | uniq -d | tr '\n' ' ')
[[ -z "$repeated" ]] || refuse 400 "Failed to deserialize query string: duplicate field \`${repeated% }\`"
# An EMPTY `metadata=` is no document, and the server's parse refuses it
# as `not JSON`; a bare `jq -e` over it exits 0 on jq-1.6 and would have
# answered it (backlog d96e38ab). So the stub asks jq_doc_text first.
. "$FIXTURES/jq.sh" || exit 98
if meta=$(param metadata); then
    { jq_doc_text "$meta" && jq -e 'type == "object" and all(.[]; type == "string")' <<<"$meta" >/dev/null 2>&1; } \
        || refuse 400 '{"error":"metadata must be a flat JSON object of string values — nested objects, arrays, numbers, booleans and null are not accepted"}'
fi
case "$method $url" in
    "POST "*/api/estate/observation) printf '{"recorded":true}\n202' ;;
    "GET "*"/api/jobs?kind=agent-run"*) cat "$FIXTURES/runs.json" ;;
    "GET "*"/api/jobs?kind=gate-run"*)
        id="${url##*agent_run%22%3A%22}"; id="${id%%%22*}"
        if has=$(param metadata_has); then
            [[ -f "$FIXTURES/submitted.refused" ]] && refuse 500 '{"error":"census refused by the fixture"}'
            [[ -s "$FIXTURES/submitted.json" ]] || exit 0
            # A 200 carrying NO document: nothing at all, or whitespace,
            # which `[ -s ]` calls a body and jq-1.6's `-e` a pass.
            [[ -f "$FIXTURES/submitted.silent" ]] && exit 0
            [[ -f "$FIXTURES/submitted.blank" ]] && { printf '  \n\t\n'; exit 0; }
            pick=$(param pick) || pick=""
            [[ -f "$FIXTURES/submitted.nopick" ]] && pick=""
            jq --arg key "$has" --arg pick "$pick" --arg full "$(param full || echo false)" \
               --argjson offset "$(param offset || echo 0)" --argjson limit "$(param limit || echo 50)" \
               --argjson total "$(cat "$FIXTURES/submitted.total" 2>/dev/null || echo null)" '
                def has_path($p): reduce $p[] as $k ({ok: true, v: .};
                    if .ok and (.v | type) == "object" and (.v | has($k)) then .v = .v[$k] else .ok = false end) | .ok;
                [ .[] | select(.metadata | has($key)) ] as $rows
                | { total: ($total // ($rows | length)), limit: $limit, offset: $offset, full: ($full == "true"),
                    data: [ $rows[$offset:$offset + $limit][]
                            | if $pick == "" then . else
                                .metadata as $m | del(.metadata)
                                | .picked = (reduce ($pick | split(","))[] as $path ({};
                                    ($path | split(".")) as $p
                                    | if ($m | has_path($p)) then .[$path] = ($m | getpath($p)) else . end))
                              end
                            | if $full == "true" then . else .steps |= map(del(.metadata, .fields)) end ] }
            ' "$FIXTURES/submitted.json"
        # The per-run read is served by the same full/slim rule as the
        # census: a page asked without `full=true` carries no step
        # metadata, so no green verdict. Until review 33bbf5a3 this branch
        # served every page whole, and a helper that dropped `full=true`
        # from its second page passed while a run whose green gate sat
        # past the first page was ended (backlog d792f11f).
        else
            if [[ "$url" == *offset=1* && -f "$FIXTURES/gates-$id-offset1.json" ]]; then page="$FIXTURES/gates-$id-offset1.json"
            elif [[ -f "$FIXTURES/gates-$id.empty" ]]; then exit 0
            elif [[ -f "$FIXTURES/gates-$id.json" ]]; then page="$FIXTURES/gates-$id.json"
            else printf '{"total":0,"data":[]}'; exit 0; fi
            if [[ "$(param full)" == true ]]; then cat "$page"
            else jq -c '.data |= map(.steps |= map(del(.metadata, .fields)))' "$page"; fi
        fi ;;
    "PATCH "*/steps/*/metadata) [[ -n "$want_code" ]] && printf '204' ;;
    # The step PUT carries the status alone (backlog e39a9d2a, design
    # 93d2bddb): a metadata body is refused, as the server's end state
    # refuses it.
    "PUT "*/steps/*)
        if [[ "$(jq -r 'has("metadata")' <<<"$body" 2>/dev/null)" == true ]]; then
            printf '{"error":"a step PUT carries no metadata body"}'; [[ -n "$want_code" ]] && printf '\n409'
        else
            [[ -n "$want_code" ]] && printf '204'
        fi ;;
    *) printf '{"error":"stub has no answer for %s %s"}' "$method" "$url"; [[ -n "$want_code" ]] && printf '\n500' ;;
esac
exit 0
STUB
chmod +x "$tmp/bin/kubectl" "$tmp/bin/curl"
cp "$here/../lib/jq.sh" "$tmp/jq.sh" || fail "could not hand the curl stub infra/lib/jq.sh"

# The stub itself, held to the server's answers before anything is judged
# by it: the nested document #1206 sent is refused through -f (curl's 22),
# its flat twin and the census by key are answered, and a repeated
# parameter is refused as the server's `duplicate field` is.
stub_says() { # expected-exit url
    local rc=0
    LOG="$tmp/log-stub" REFUSED="$tmp/refused-stub" FIXTURES="$tmp" "$tmp/bin/curl" -fsS "$2" >/dev/null 2>&1 || rc=$?
    [[ $rc == "$1" ]] || fail "the curl stub exited $rc for $2, where the jobs API's answer is exit $1 — the stub models a server that does not exist"
}
nested=$(jq -rn --arg run "$MODERN_RED" '{gate_submission:{source:{agent_run:$run}}}|tojson|@uri')
flat=$(jq -rn --arg run "$MODERN_RED" '{agent_run:$run}|tojson|@uri')
stub_says 22 "http://stub/api/jobs?kind=gate-run&metadata=$nested&limit=50&full=true&offset=0"
stub_says 0  "http://stub/api/jobs?kind=gate-run&metadata=$flat&limit=50&full=true&offset=0"
stub_says 0  "http://stub/api/jobs?kind=gate-run&metadata_has=gate_submission&limit=50&full=false&offset=0"
stub_says 22 "http://stub/api/jobs?kind=gate-run&metadata_has=gate_submission&full=false&limit=50&full=true&offset=0"
# An empty document is not JSON to the server's parse; jq-1.6's `-e` alone
# would have let the stub answer it 200.
stub_says 22 "http://stub/api/jobs?kind=gate-run&metadata=&limit=50&full=true&offset=0"

run_observer() {
    local work="$tmp/work-$1"
    mkdir -p "$work"
    : >"$tmp/log-$1"; : >"$tmp/refused-$1"
    LOG="$tmp/log-$1" REFUSED="$tmp/refused-$1" FIXTURES="$tmp" PATH="$tmp/bin:$PATH" JOBS_API="http://stub" \
        BOSS_OBSERVE_WORK="$work" BOSS_GATE_NAMESPACE="boss-dev" BOSS_DEV_NAMESPACE="boss-dev" \
        bash "$tmp/observe.sh" >"$tmp/out-$1" 2>&1
}

# ----- 1-5: the dead hosts' runs ended, nothing else touched ---------
run_observer end; rc=$?
[[ $rc -eq 0 ]] || { cat "$tmp/out-end" >&2; fail "the observer exited $rc"; }
grep -q 'POST	http://stub/api/estate/observation' "$tmp/log-end" \
    || { cat "$tmp/out-end" >&2; fail "the node observation was not posted — ending runs must ride behind it, never replace it"; }
[[ ! -s "$tmp/refused-end" ]] \
    || { cat "$tmp/refused-end" >&2; fail "the observer sent a request the jobs API refuses — every run behind it is left for the clock (backlog d792f11f)"; }
puts=$(grep -c '^PUT	' "$tmp/log-end")
[[ "$puts" -eq 4 ]] || { cat "$tmp/log-end" "$tmp/out-end" >&2; fail "expected exactly FOUR step writes (evicted host, absent host, red-gated run, red-gated run whose gate carries a submission), got $puts"; }
census_reads=$(grep -c '^GET	http://stub/api/jobs?kind=gate-run&metadata_has=gate_submission&.*&offset=0	' "$tmp/log-end")
[[ "$census_reads" -eq 1 ]] || { cat "$tmp/log-end" >&2; fail "the submitted census was read $census_reads times in one pass — once a pass, not once a run"; }
for r in "$EVICTED:boss-dev-bc5b956bf-wvsrg:Failed/Evicted" "$GONE:boss-dev-bc5b956bf-lx2cw:no longer exists" "$RED:boss-dev-859b7899cc-wf8hk:no longer exists" "$MODERN_RED:boss-dev-bc5b956bf-lx2cw:no longer exists"; do
    id="${r%%:*}"; rest="${r#*:}"; host="${rest%%:*}"; seen="${rest#*:}"
    # Two writes (backlog e39a9d2a, Stage 2): the keys through the step
    # merge door, then the status alone. The server keeps the step's
    # stored keys, so none is read and sent back.
    merge=$(grep -n "^PATCH	http://stub/api/jobs/$id/steps/${id:0:8}-u/metadata	" "$tmp/log-end") \
        || { cat "$tmp/log-end" >&2; fail "run $id (host $host): building's keys were not written through the step merge door"; }
    line=$(grep -n "^PUT	http://stub/api/jobs/$id/steps/${id:0:8}-u	" "$tmp/log-end") \
        || { cat "$tmp/log-end" >&2; fail "run $id (host $host) was not ended on its building step"; }
    [[ "${merge%%:*}" -lt "${line%%:*}" ]] || fail "run $id: the status flipped before the keys landed — died is judged at the flip"
    md=$(printf '%s' "$merge" | cut -f3-)
    body=$(printf '%s' "$line" | cut -f3-)
    [[ "$(jq -c '.' <<<"$body")" == '{"status":"completed"}' ]] \
        || fail "run $id: the step PUT must carry the status alone, never a metadata body (body: $body)"
    [[ "$(jq -r '.result' <<<"$md")" == died ]] || fail "run $id: the result written is not \`died\` (merge: $md)"
    [[ "$(jq -r 'has("authority_role")' <<<"$md")" == false ]] \
        || fail "run $id: the merge re-sent a stored key — only the observer's own keys ride the door (merge: $md)"
    [[ "$(jq -r '.host_gone.host' <<<"$md")" == "$host" ]] || fail "run $id: host_gone does not name the host (merge: $md)"
    grep -qF "$seen" <<<"$(jq -r '.host_gone.seen' <<<"$md")" \
        || fail "run $id: host_gone does not say what was seen ('$seen') — a verdict must name what failed (merge: $md)"
done
for id in "$LIVE" "$ELSEWHERE" "$GATING" "$GREEN" "$REPORTING" "$SILENT" "$MODERN_OPEN"; do
    grep -qE "^(PUT|PATCH)	http://stub/api/jobs/$id/" "$tmp/log-end" \
        && { cat "$tmp/log-end" >&2; fail "run $id was written — a live host, a foreign host, a gate still owning the ending, or a finished build must be left alone"; }
done
for g in aaaaaaaa-0000-4000-8000-00000000000a dddd0002-0000-4000-8000-00000000000b; do
    grep -q "$g is open or green" "$tmp/out-end" \
        || { cat "$tmp/out-end" >&2; fail "the run left to its open gate $g did not name that gate-run on stdout — quiet is a loan against the next diagnosis"; }
done
grep -q 'submitted gate-runs: read 4 whole' "$tmp/out-end" \
    || { cat "$tmp/out-end" >&2; fail "the census of submitted gate-runs was not spoken with its count"; }
grep -q 'building ended died' "$tmp/out-end" \
    || { cat "$tmp/out-end" >&2; fail "the ended runs were not spoken on stdout"; }

# ----- 6: a refused read costs nothing but a line --------------------
PODS_FORBIDDEN=1 run_observer refused; rc=$?
[[ $rc -eq 0 ]] || { cat "$tmp/out-refused" >&2; fail "the observer exited $rc when the pods read was refused — a later duty took the first with it"; }
grep -q 'POST	http://stub/api/estate/observation' "$tmp/log-refused" \
    || fail "the observation was not posted when the pods read was refused"
grep -qE '^(PUT|PATCH)	' "$tmp/log-refused" && fail "a refused pods read still produced a step write"
grep -qi 'forbidden' "$tmp/out-refused" \
    || { cat "$tmp/out-refused" >&2; fail "the refused pods read was not spoken on stdout with the server's reason"; }

# Durable ownership cannot disappear when its compatibility index is
# corrupted, and a negative decision cannot come from a partial page.
printf '{"total":1,"data":[%s]}\n' "$(run "$GONE" boss-dev-bc5b956bf-lx2cw ready)" >"$tmp/runs.json"
printf '{"total":0,"data":[]}\n' >"$tmp/gates-$GONE.json"
durable=$(gate dddddddd-0000-4000-8000-00000000000d open '' | jq --arg run "$GONE" '
    .metadata.agent_run = "wrong-index" |
    {contract_version:1,source:{agent_run:$run}} as $source |
    .metadata.gate_submission=$source | .metadata._immutable_metadata={gate_submission:$source}')
ownership_failures=0
owned_kept() {
    local label="$1" status=0
    run_observer "$label" || status=$?
    if [[ $status != 0 ]] || grep -qE "^(PUT|PATCH)[[:space:]]http://stub/api/jobs/$GONE/" "$tmp/log-$label" \
        || ! grep -qE "run $GONE: .*(left for the clock|is open or green)" "$tmp/out-$label"; then
        cat "$tmp/runs.json" "$tmp/gates-$GONE.json" "$tmp/submitted.json" "$tmp/log-$label" "$tmp/out-$label" >&2
        echo "durable observer control $label: wrong run completion, observer failure, or a retention not spoken" >&2
        ownership_failures=$((ownership_failures+1))
    fi
}
# The positive control the retentions below are measured against: the
# same run, its gate filed as every gate is now — flat stamp and both
# submission copies naming it — and red. Nothing is wrong, so it ENDS;
# each control after it breaks exactly one thing and must not.
owned_ended() {
    local label="$1" status=0
    run_observer "$label" || status=$?
    if [[ $status != 0 ]] || [[ -s "$tmp/refused-$label" ]] \
        || ! grep -qE "^PUT[[:space:]]http://stub/api/jobs/$GONE/steps/${GONE:0:8}-u[[:space:]]" "$tmp/log-$label"; then
        cat "$tmp/runs.json" "$tmp/gates-$GONE.json" "$tmp/submitted.json" "$tmp/refused-$label" "$tmp/log-$label" "$tmp/out-$label" >&2
        echo "durable observer control $label: a run whose only gate is red, read whole and agreeing, was not ended" >&2
        ownership_failures=$((ownership_failures+1))
    fi
}
both_red=$(gate eeee0001-0000-4000-8000-00000000000e closed failed | submitted "$GONE")
printf '{"total":1,"data":[%s]}\n' "$both_red" >"$tmp/gates-$GONE.json"
printf '[%s,%s]\n' "$both_red" "$foreign_open" >"$tmp/submitted.json"
owned_ended indexed-red
# The census refused, cut short, silent, or served by a server that
# ignored the pick: the same red gate, and the run is retained.
: >"$tmp/submitted.refused"
owned_kept census-refused
rm -f "$tmp/submitted.refused"
printf '3\n' >"$tmp/submitted.total"
owned_kept census-truncated
rm -f "$tmp/submitted.total"
: >"$tmp/submitted.nopick"
owned_kept census-without-pick
rm -f "$tmp/submitted.nopick"
# The census answered 200 with an EMPTY body, then with whitespace only:
# no document is not "no gate names this run". A census that said nothing
# cannot rule out an open gate naming the run only in its submission, so
# even with the flat read's red gate in hand the run is retained.
: >"$tmp/submitted.silent"
owned_kept census-empty-body
rm -f "$tmp/submitted.silent"
: >"$tmp/submitted.blank"
owned_kept census-blank-body
rm -f "$tmp/submitted.blank"
# Another run's submission the observer cannot read refuses EVERY run's
# decision: nobody can say it does not name this one.
printf '[%s,%s]\n' "$both_red" "$(jq '.metadata.gate_submission = "unreadable"' <<<"$foreign_open")" >"$tmp/submitted.json"
owned_kept unreadable-submission
printf '[%s,%s]\n' "$both_red" "$(jq '.metadata.gate_submission.source.agent_run = 7' <<<"$foreign_open")" >"$tmp/submitted.json"
owned_kept non-string-owner
# The flat stamp names this run and the submission another: conflicting.
conflict=$(gate eeee0002-0000-4000-8000-00000000000f closed failed | submitted "$GONE" "$FOREIGN")
printf '{"total":1,"data":[%s]}\n' "$conflict" >"$tmp/gates-$GONE.json"
printf '[%s]\n' "$conflict" >"$tmp/submitted.json"
owned_kept flat-names-run-submission-does-not
# Only the bound copy names this run; the stamp and the recorded copy name
# another. The flat read cannot return it, so it is a moved index.
bound_only=$(gate eeee0003-0000-4000-8000-000000000010 open '' | submitted "$FOREIGN" "$FOREIGN" "$GONE")
printf '{"total":1,"data":[%s]}\n' "$both_red" >"$tmp/gates-$GONE.json"
printf '[%s,%s]\n' "$both_red" "$bound_only" >"$tmp/submitted.json"
owned_kept bound-copy-names-run
printf '{"total":0,"data":[]}\n' >"$tmp/gates-$GONE.json"
printf '[%s]\n' "$durable" >"$tmp/submitted.json"
owned_kept locator-corruption
printf '[%s]\n' "$(jq 'del(.metadata._immutable_metadata)' <<<"$durable")" >"$tmp/submitted.json"
owned_kept unbound-presence
: >"$tmp/submitted.json"
owned_kept canonical-silence
printf '[]\n' >"$tmp/submitted.json"
legacy_red=$(gate eeeeeeee-0000-4000-8000-00000000000e closed failed | jq --arg run "$GONE" '.metadata.agent_run=$run')
printf '{"total":2,"data":[%s]}\n' "$legacy_red" >"$tmp/gates-$GONE.json"
owned_kept incomplete-pages
printf '{"total":2,"data":[%s]}\n' "$legacy_red" >"$tmp/gates-$GONE-offset1.json"
owned_kept repeated-page
legacy_live=$(gate ffffffff-0000-4000-8000-00000000000f open '' | jq --arg run "$GONE" '.metadata.agent_run=$run')
printf '{"total":2,"data":[%s]}\n' "$legacy_live" >"$tmp/gates-$GONE-offset1.json"
owned_kept later-page-owner
if ! grep -q 'ffffffff-0000-4000-8000-00000000000f' "$tmp/out-later-page-owner"; then
    cat "$tmp/log-later-page-owner" "$tmp/out-later-page-owner" >&2
    echo 'observer never identified the owner on its later page' >&2
    ownership_failures=$((ownership_failures+1))
fi
# A CLOSED GREEN gate on the second page keeps its run, and every page of
# the per-run read asks for whole rows. Review 33bbf5a3 measured the
# helper sending `full=true` on page one and its own validation word in
# its place on page two, so a green verdict past the first page arrived
# slim, read as no verdict, and the run was ended died (backlog d792f11f).
legacy_green=$(gate abababab-0000-4000-8000-000000000011 closed green | jq --arg run "$GONE" '.metadata.agent_run=$run')
printf '{"total":2,"data":[%s]}\n' "$legacy_green" >"$tmp/gates-$GONE-offset1.json"
owned_kept later-page-green
if ! grep -q 'abababab-0000-4000-8000-000000000011 is open or green' "$tmp/out-later-page-green"; then
    cat "$tmp/log-later-page-green" "$tmp/out-later-page-green" >&2
    echo 'observer did not name the green gate on its later page as the owner of the ending' >&2
    ownership_failures=$((ownership_failures+1))
fi
slim_pages=$(grep -E "^GET[[:space:]]http://stub/api/jobs\?kind=gate-run&metadata=" "$tmp/log-later-page-green" | grep -cv '&full=true&')
if [[ "$slim_pages" != 0 ]]; then
    cat "$tmp/log-later-page-green" >&2
    echo "the per-run gate read asked $slim_pages page(s) without full=true — a verdict on them is invisible" >&2
    ownership_failures=$((ownership_failures+1))
fi
[[ $ownership_failures == 0 ]] || fail "$ownership_failures durable ownership/pagination controls failed"

# A failed local accumulation cannot turn one recorded owner into [].
if (
    . "$here/../lib/jobs-pages.sh" || exit 3
    job_pages_get() { printf '{"total":1,"data":[{"id":"owner"}]}'; }
    mv() { return 1; }
    read_job_pages 'kind=gate-run' "$tmp/failed-accumulation" >"$tmp/failed-accumulation.json"
); then
    fail 'a refused page-accumulation write returned a confident empty ownership list'
fi

echo "a-dead-host-ends-its-runs: ok — legacy dead-host decisions preserved; durable/index ambiguity and incomplete reads retain runs; later-page ownership is observed"
