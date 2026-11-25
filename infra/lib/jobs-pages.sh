# Sourced by bounded record readers. The caller supplies job_pages_get(query).
# Every original page and error remains under the requested prefix.
#
# The third argument is the row SHAPE, `full=true` unless named. A census
# that reads only a picked projection (`pick=...`) asks `full=false`: the
# server refuses a repeated parameter, so the shape cannot ride in the
# query beside this default, and whole steps on 1,458 submitted gate-runs
# weighed 4.7 MB a page where the pick weighed 1.0 MB (measured
# 2026-11-20, backlog d792f11f).
read_job_pages() (
    query=$1; prefix=$2; shape=${3:-full=true}; offset=0; expected=; pages=0
    printf '[]\n' >"$prefix.rows" || return 1
    while [ "$pages" -lt 1000 ]; do
        page="$prefix.page-$pages.json"
        job_pages_get "$query&limit=50&$shape&offset=$offset" >"$page" 2>"$prefix.page-$pages.stderr" || return 1
        # The page's validity has a name of its own: review 33bbf5a3 found
        # it written over `shape`, so every page after the first asked
        # `&valid&` and arrived slim (backlog d792f11f).
        page_ok=$(jq -r 'if (.data|type)=="array" and (.total|type)=="number" and .total>=0 and .total==(.total|floor) and all(.data[]; (.id|type)=="string" and .id!="") then "valid" else "invalid" end' "$page" 2>>"$prefix.page-$pages.stderr") || return 1
        [ "$page_ok" = valid ] || return 1
        total=$(jq -r .total "$page"); count=$(jq -r '.data|length' "$page")
        [ -z "$expected" ] && expected=$total
        [ "$total" = "$expected" ] || return 1
        jq -s '.[0] + .[1].data' "$prefix.rows" "$page" >"$prefix.next" || return 1
        mv "$prefix.next" "$prefix.rows" || return 1
        unique=$(jq -r '([.[].id]|unique|length)==length' "$prefix.rows") || return 1
        [ "$unique" = true ] || return 1
        offset=$((offset + count)); pages=$((pages + 1))
        [ "$offset" -le "$total" ] || return 1
        [ "$offset" -ne "$total" ] || { cat "$prefix.rows" || return 1; return 0; }
        [ "$count" -gt 0 ] || return 1
    done
    return 1
)
