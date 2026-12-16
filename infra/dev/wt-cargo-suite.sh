# wt-cargo-suite.sh — `wt-cargo suite <crate>`: a crate's whole test
# suite (`cargo test -p <crate> --all-features --no-fail-fast`, the
# gate's own flags) run in chunks that each fit a builder's tool call,
# resumable across calls. Sourced by wt-cargo once the per-worktree
# target, its lock and the job bound are set; `runner` is its cargo argv
# (niced for a builder) and `root` its worktree.
#
# WHY (backlog ede6245a, 2026-09-28). Triage run ed6ad65a read twenty
# builder logs from that day: the boss-testing suite spent 410-782 s in
# test execution alone and 411-1128 s with its compile — median 11.2
# min, 12 of 20 past the ten-minute window one tool call gets, after
# which the harness moves the call to the background by itself. Rule 4
# of the builder rules asks for the whole suite before the push and rule
# 9 forbids background tasks, so every boss-testing car broke one of the
# two, and builders split the suite into halves by hand. The suite grew
# from 169 to 206 binaries in two days, so a split typed into the rules
# would cross the window again within days (CLAUDE.md 9a).
#
# No single call can run such a suite however it is chunked, so a call
# runs chunks until its BUDGET is spent and stops; the next call on the
# same tree resumes. The pieces:
#
#   * the targets are cargo's own list, read at run time from `cargo
#     metadata` — never typed, so it cannot drift, and it links nothing;
#   * a chunk is sized by each target's MEASURED duration (libtest's
#     `finished in`, kept per crate under the scratch root so a new
#     worktree inherits it), not by count: gate_sh.rs at ~63 s and
#     a_lint_that_scanned_nothing_is_red.rs at 30-180 s end up in chunks
#     of their own. An unmeasured target is estimated at the default;
#   * a pass is recorded against a key of the TREE (HEAD, the diff
#     against it, every untracked file), so any change starts over, and
#     only a call that finds every target passed on this tree exits 0 —
#     a call cut short can never read as green;
#   * every chunk prints ONE result line; a red chunk's whole log is
#     printed, because a verdict someone must re-derive is not a verdict.
#
# DISK, TOO (backlog e9e9c2b6, design 831a2f20 D2, 2026-12-07). Time-
# chunking was not disk-chunking: the list used to come from a `--no-run`
# build that linked EVERY test binary before the first chunk ran, and
# nothing removed one after. boss-jobs alone (424 binaries plus the lib,
# `--all-features`) filled a 40 GiB dev-build worker twice — "DISK FULL
# IN THE WORKER: 0.0 GiB free of 39.1" (run 784ddafc, 250d01da) — and the
# workaround that went green (run 3347506e) ran `cargo clean` between
# batches and rebuilt every dependency cold each time. So:
#
#   * a chunk links ONLY its own targets (`--no-run --message-format
#     json`, which names each executable cargo produced), runs them, then
#     deletes exactly those test executables, and its integration tests'
#     incremental caches. Dependency rlibs and the crate's lib stay, so
#     the next chunk relinks only its own test crates; what the volume
#     holds is the shared rlibs plus ONE chunk. The caches were measured,
#     not assumed: with only the executables deleted, boss-jobs still
#     grew 4.3 GiB over 60 targets in this car's worker (run 91c9565e),
#     8.1 GiB of debug/incremental at 12-150 MB a test crate — on course
#     to fill 40 GiB before its 429 targets were through;
#   * the executables are listed in a pending file before they run, so
#     a call killed mid-chunk has them deleted by the next call;
#   * free space on the target's volume is read before every chunk, and
#     below the floor the call stops NOT GREEN YET (75) naming it — a
#     full volume is never a red verdict on the branch. The floor is
#     dev-build.py's WORKER_FULL_BYTES, the bound under which the
#     controller names a failure DISK FULL IN THE WORKER (pinned equal
#     by wt_cargo_sh::the_suites_floor_is_the_controllers_disk_full_bound).
#
# Exit: 0 every target passed on this tree; 101 a target failed (named);
# 75 the call stopped at its budget, or at the disk floor, with targets
# left — run it again; 2 usage. Tunables (seconds): WT_SUITE_BUDGET_SECS
# (360 — a call starts no chunk that its estimate says would end past
# this, and always runs at least one, so a cold compile plus one chunk
# still fits ten minutes), WT_SUITE_CHUNK_SECS (60),
# WT_SUITE_DEFAULT_SECS (5 — the measured suites average 2-4 s a
# binary); and WT_SUITE_MIN_FREE_BYTES (the disk floor, in bytes).

# `--lib`, `--test alpha`, `--doc`… for one target key.
wt_suite_selector() {
    case "$1" in
        lib) printf '%s\n' --lib ;;
        doc) printf '%s\n' --doc ;;
        *:*) printf '%s\n' "--${1%%:*}" "${1#*:}" ;;
    esac
}

# Bytes free to an unprivileged writer on the filesystem holding $1, or
# nothing (and nonzero) when df did not answer with a number.
wt_suite_free() {
    df -Pk "$1" 2>/dev/null | awk 'NR == 2 && $4 ~ /^[0-9]+$/ { printf "%.0f\n", $4 * 1024; ok = 1 } END { exit !ok }'
}

# Delete $1 — a file, or a directory under an incremental/ — if it
# stands inside this worktree's own target dir; otherwise, or when
# either place cannot be established, delete nothing and return nonzero.
# The place is where $1's directory RESOLVES, not how the path is
# spelled: a link inside the target leads `rm` out of it under a path
# that reads as inside (review e9e0cf59 F1, 2026-12-16). Judged and
# deleted from the one directory this subshell stands in, so a link
# changed between the two moves nothing. $1's own last name may be a
# link: rm takes the link, never what it names. Never an rlib. Both
# places are read from PWD, which `cd -P` sets to the resolved name (-e:
# or fails), never from `$(pwd -P)`: that drops a trailing newline, and
# two directories whose names differ only there then read as one.
wt_suite_delete_inside() (
    name=${1##*/}
    case "$name" in ""|.|..|*.rlib|*.rmeta) exit 1 ;; esac
    case "$CARGO_TARGET_DIR" in /*) ;; *) exit 1 ;; esac
    case "$1" in /*/*) ;; *) exit 1 ;; esac
    cd -eP -- "$CARGO_TARGET_DIR" 2>/dev/null || exit 1
    top=$PWD
    cd -eP -- "${1%/*}" 2>/dev/null || exit 1
    case "$PWD/" in "$top"/*) ;; *) exit 1 ;; esac
    case "${PWD#"$top"}/$name" in
        */incremental/*) rm -rf -- "./$name" ;;
        *) rm -f -- "./$name" ;;
    esac
    [ ! -e "./$name" ] && [ ! -L "./$name" ]
)

# Delete everything the pending file $1 lists — a chunk's test
# executables, as cargo named them, and its integration tests'
# incremental caches — then the file. Never an rlib, and never anything
# outside this worktree's own target dir, whatever the file says: what
# was not deleted is said, not passed over, and never changes the
# suite's verdict. WHERE inside the target dir is cargo's business:
# matched as `*/deps/*` until backlog 42041d35 (2026-12-16), which cargo
# 1.100's layout (build/<package>/<hash>/out/) never is, so a toolchain
# bump would have deleted nothing in silence and brought the full volume
# back.
wt_suite_unlink() {
    [ -f "$1" ] || return 0
    local p="" kept=0 first=""
    while IFS= read -r p; do
        wt_suite_delete_inside "$p" || { kept=$((kept + 1)); first=${first:-$p}; }
    done < "$1"
    # What read leaves without a newline is a line cut off as it was
    # written, perhaps half a path: kept and said, not guessed at.
    [ -z "$p" ] || { kept=$((kept + 1)); first=${first:-$p}; }
    rm -f -- "$1"
    [ "$kept" -eq 0 ] || echo "wt-cargo suite: WARNING — $first is not deleted, the first of $kept such: the clean-up takes only test executables and incremental caches inside $CARGO_TARGET_DIR, so each chunk adds its own to the volume that holds them (backlog 42041d35)" >&2
}

# The incremental directory the build of test executable $1 wrote: the
# nearest one above it, inside the target dir. Nothing when there is none
# (CARGO_INCREMENTAL=0).
wt_suite_incremental() {
    local up=${1%/*}
    while [ "${up#"$CARGO_TARGET_DIR"/}" != "$up" ]; do
        if [ -d "$up/incremental" ]; then
            printf '%s\n' "$up/incremental"
            return 0
        fi
        up=${up%/*}
    done
}

# A fingerprint of the tree as the suite sees it. Built AFTER `cargo
# metadata`, so a Cargo.lock it writes is part of it.
wt_suite_tree_key() {
    {
        printf '%s\n' "$1"
        git -C "$root" rev-parse HEAD 2>/dev/null || echo no-head
        git -C "$root" diff HEAD --binary 2>/dev/null || true
        (cd "$root" && git ls-files -o --exclude-standard -z | xargs -0 -r sha256sum)
    } | sha256sum | cut -c1-16
}

wt_suite() {
    if [ $# -ne 1 ] || [ -z "${1:-}" ] || [ "${1#-}" != "$1" ]; then
        echo "usage: wt-cargo suite <crate> — cargo test -p <crate> --all-features, in chunks that fit a tool call; run it again until it exits 0" >&2
        return 2
    fi
    local crate=$1
    command -v jq >/dev/null 2>&1 || { echo "wt-cargo suite: jq is needed to read cargo's target list" >&2; return 2; }
    local budget=${WT_SUITE_BUDGET_SECS:-360} cap=${WT_SUITE_CHUNK_SECS:-60} dflt=${WT_SUITE_DEFAULT_SECS:-5}
    local v
    for v in "$budget" "$cap" "$dflt"; do
        case ${v:-empty} in empty|*[!0-9]*) echo "wt-cargo suite: WT_SUITE_*_SECS must be whole seconds, got '$v'" >&2; return 2 ;; esac
    done
    # The disk floor: WORKER_FULL_BYTES in infra/dev/dev-build.py, the
    # same expression, pinned equal (CLAUDE.md 9a).
    local floor=${WT_SUITE_MIN_FREE_BYTES:-$((2 * 2 ** 30))}
    case ${floor:-empty} in empty|*[!0-9]*) echo "wt-cargo suite: WT_SUITE_MIN_FREE_BYTES must be whole bytes, got '$floor'" >&2; return 2 ;; esac

    local state_dir="$CARGO_TARGET_DIR/wt-cargo-suite"
    local times_dir="${WT_TARGET_ROOT:-/scratch}/wt-cargo-suite-times"
    mkdir -p "$state_dir/logs"
    local state="$state_dir/$crate.state" times="$times_dir/$crate.tsv"
    local pending="$state_dir/$crate.linked"

    # 0. Test executables a call killed mid-chunk left linked: delete
    #    them before anything reads the volume's free space.
    wt_suite_unlink "$pending"

    # 1. The target list, from `cargo metadata`: cargo's own list of the
    #    package's targets, and it links nothing (backlog e9e9c2b6). A
    #    target runs under `cargo test` when its `test` is set; a library
    #    with `doctest` set adds the doctests.
    local listing="$state_dir/$crate.metadata.json" rc=0
    "${runner[@]}" metadata --format-version 1 > "$listing" || rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "wt-cargo suite: cargo metadata failed (cargo exit $rc) — no test ran" >&2
        return "$rc"
    fi
    # A count, not `jq -e`: a listing with no document prints nothing,
    # and nothing is refused here rather than read as a pass (d96e38ab).
    local found
    found=$(jq -r --arg c "$crate" '[.workspace_members as $m | .packages[] | . as $p
            | select(.name == $c and any($m[]; . == $p.id))] | length' "$listing" 2>/dev/null) || found=""
    case ${found:-empty} in
        empty|*[!0-9]*) echo "wt-cargo suite: cargo metadata's listing could not be read — no test ran" >&2; return 2 ;;
        0) echo "wt-cargo suite: no package named $crate in this workspace — no test ran" >&2; return 101 ;;
    esac
    local -a targets=()
    mapfile -t targets < <(jq -r --arg c "$crate" '
        .workspace_members as $m | .packages[] | . as $p
        | select(.name == $c and any($m[]; . == $p.id))
        | .targets[] as $t
        | (if ($t.kind | index("test")) then [2, "test:" + $t.name]
           elif ($t.kind | index("bin")) then [1, "bin:" + $t.name]
           elif ($t.kind | index("bench")) then [3, "bench:" + $t.name]
           elif ($t.kind | index("example")) then [4, "example:" + $t.name]
           elif ($t.kind | index("custom-build")) then empty
           else [0, "lib"] end) as $k
        | (if $t.test then [$k[0], $k[1]] else empty end), (if $t.doctest then [5, "doc"] else empty end)
        | @tsv' "$listing" | sort -t$'\t' -k1,1n -k2,2 -u | cut -f2-)
    local -A exe_of=()
    local total=${#targets[@]}
    if [ "$total" -eq 0 ]; then
        echo "wt-cargo suite: $crate has no test targets — nothing to run"
        return 0
    fi

    # 2. What has already passed on THIS tree.
    local key
    key=$(wt_suite_tree_key "$crate")
    local -A result=()
    local t r
    if [ -f "$state" ] && [ "$(head -n1 "$state")" = "key $key" ]; then
        while IFS=$'\t' read -r t r; do result[$t]=$r; done < <(tail -n +2 "$state")
    else
        printf 'key %s\n' "$key" > "$state"
    fi
    local -A est=()
    if [ -f "$times" ]; then
        while IFS=$'\t' read -r t r; do
            case ${r:-empty} in empty|*[!0-9]*) ;; *) est[$t]=$r ;; esac
        done < "$times"
    fi

    # 3. Chunks, greedily in cargo's run order: a target joins the open
    #    chunk while the chunk's estimate stays under the cap; the
    #    doctests always stand alone, since cargo will not mix `--doc`.
    local -a chunks=() chunk_est=()
    local cur="" cur_est=0 e
    for t in "${targets[@]}"; do
        [ "${result[$t]:-}" = pass ] && continue
        e=${est[$t]:-$dflt}
        if [ -n "$cur" ] && { [ "$t" = doc ] || [ $((cur_est + e)) -gt "$cap" ]; }; then
            chunks+=("$cur"); chunk_est+=("$cur_est"); cur=""; cur_est=0
        fi
        cur="${cur:+$cur }$t"; cur_est=$((cur_est + e))
        if [ "$t" = doc ]; then chunks+=("$cur"); chunk_est+=("$cur_est"); cur=""; cur_est=0; fi
    done
    [ -z "$cur" ] || { chunks+=("$cur"); chunk_est+=("$cur_est"); }

    # 4. Run until the budget, or the disk floor. SECONDS counts from
    #    wt-cargo's own start, so the seed and the floor pass are already
    #    spent; the measured estimates are libtest's run time alone, so
    #    the last chunk's link time is added to the next one's.
    local i n=0 log start_c wall crc exe cn inc inc_dir parsed base st secs free linked built=0 stopped_at="" stop_rc=0
    local -a sel failed_here
    local -A seen=() took=()
    for i in "${!chunks[@]}"; do
        if [ "$n" -gt 0 ] && [ $((SECONDS + chunk_est[i] + built)) -gt "$budget" ]; then break; fi
        free=$(wt_suite_free "$CARGO_TARGET_DIR") || free=""
        if [ -z "$free" ]; then
            echo "wt-cargo suite: the free space on $CARGO_TARGET_DIR's volume could not be read, and no reading is not room — this call links nothing more" >&2
            stopped_at="an unread volume"
            break
        fi
        if [ "$free" -lt "$floor" ]; then
            echo "wt-cargo suite: $CARGO_TARGET_DIR's volume has $(awk -v b="$free" 'BEGIN { printf "%.1f", b / 2 ^ 30 }') GiB free, below the $(awk -v b="$floor" 'BEGIN { printf "%.1f", b / 2 ^ 30 }') GiB floor (WT_SUITE_MIN_FREE_BYTES, dev-build.py's WORKER_FULL_BYTES) — this call links nothing more, so a full volume is not read as a red branch. A whole suite's verdict belongs to the gate (builder rule 4); to keep working here, run the targets your change touches with wt-cargo test -p $crate --test <name>." >&2
            stopped_at="the disk floor"
            break
        fi
        n=$((n + 1))
        sel=()
        for t in ${chunks[i]}; do mapfile -t -O "${#sel[@]}" sel < <(wt_suite_selector "$t"); done
        log="$state_dir/logs/$crate-$(date -u +%Y%m%dT%H%M%SZ)-$$-$n.log"
        linked="$state_dir/$crate.chunk.json"
        start_c=$SECONDS
        # Link this chunk's targets and nothing else; cargo names each
        # test executable it produced, and every one is listed in the
        # pending file before it runs, so it is deleted however the call
        # ends. The doctests link nothing that stays (rustdoc builds each
        # in a temporary dir), and cargo refuses `--doc --no-run`.
        crc=0
        : > "$linked"
        : > "$log"
        if [ "${chunks[i]}" != doc ]; then
            "${runner[@]}" test -p "$crate" --all-features --no-run \
                --message-format json-render-diagnostics "${sel[@]}" > "$linked" 2> "$log" || crc=$?
        fi
        exe_of=()
        while IFS=$'\t' read -r t exe; do
            [ -n "$t" ] || continue
            printf '%s\n' "$exe" >> "$pending"
            exe_of[$t]=$(basename "$exe")
            # An integration test's incremental cache goes with it: its
            # crate is built once per tree and no other chunk reads it.
            # The lib's and the bins' share their crate's name with the
            # normal build, so they stay.
            case "$t" in
                test:*)
                    cn=${t#test:}
                    cn=${cn//-/_}
                    inc_dir=$(wt_suite_incremental "$exe")
                    for inc in ${inc_dir:+"$inc_dir/$cn"-*}; do
                        [ ! -d "$inc" ] || printf '%s\n' "$inc" >> "$pending"
                    done
                    ;;
            esac
        done < <(jq -r '
            select(.reason == "compiler-artifact" and .profile.test == true and .executable != null)
            | .target as $t
            | (if ($t.kind | index("test")) then "test:" + $t.name
               elif ($t.kind | index("bin")) then "bin:" + $t.name
               elif ($t.kind | index("bench")) then "bench:" + $t.name
               elif ($t.kind | index("example")) then "example:" + $t.name
               else "lib" end) as $k
            | [$k, .executable] | @tsv' "$linked" 2>/dev/null)
        built=$((SECONDS - start_c))
        if [ "$crc" -ne 0 ]; then
            wt_suite_unlink "$pending"
            echo "----- $log (cargo exit $crc) -----"
            cat "$log"
            echo "----- end of $log -----"
            echo "wt-cargo suite: chunk $n's build failed (cargo exit $crc) — its targets did not run: ${chunks[i]}"
            stop_rc=$crc
            break
        fi
        "${runner[@]}" test -p "$crate" --all-features --no-fail-fast "${sel[@]}" >> "$log" 2>&1 || crc=$?
        wt_suite_unlink "$pending"
        wall=$((SECONDS - start_c))
        # libtest's own words: `Running … (<exe>)` or `Doc-tests`, then
        # `test result: ok.|FAILED. … finished in <s>s`.
        seen=(); took=()
        parsed=$(awk '
            /^[[:space:]]+Running / { n = split($0, a, "("); p = a[n]; sub(/\).*/, "", p); m = split(p, b, "/"); cur = b[m]; next }
            /^[[:space:]]+Doc-tests / { cur = "-doc-"; next }
            /^test result: / {
                s = ($3 == "ok.") ? "ok" : "FAILED"; f = ""
                if (match($0, /finished in [0-9.]+s/)) f = substr($0, RSTART + 12, RLENGTH - 13)
                if (cur != "") print cur "\t" s "\t" f
                cur = ""
            }' "$log")
        while IFS=$'\t' read -r base st secs; do
            [ -n "$base" ] || continue
            [ "$st" = ok ] && [ "${seen[$base]:-}" != FAILED ] && seen[$base]=ok
            [ "$st" = FAILED ] && seen[$base]=FAILED
            # Rounded up, and never below 1 s: a binary that tests
            # nothing still costs its start-up and cargo's fresh check.
            [ -z "$secs" ] || took[$base]=$(awk -v s="$secs" 'BEGIN { c = int(s + 0.999); printf "%d", (c < 1 ? 1 : c) }')
        done <<< "$parsed"
        failed_here=()
        for t in ${chunks[i]}; do
            if [ "$t" = doc ]; then base=-doc-; else base=${exe_of[$t]:-?}; fi
            if [ "$crc" -eq 0 ] || [ "${seen[$base]:-}" = ok ]; then r=pass; else r=fail; failed_here+=("$t"); fi
            result[$t]=$r
            printf '%s\t%s\n' "$t" "$r" >> "$state"
            if [ "$t" = doc ]; then est[$t]=$((wall < 1 ? 1 : wall)); elif [ -n "${took[$base]:-}" ]; then est[$t]=${took[$base]}; fi
        done
        if [ "${#failed_here[@]}" -eq 0 ]; then
            echo "wt-cargo suite: chunk $n ok — $(wc -w <<< "${chunks[i]}") targets in ${wall}s (est ${chunk_est[i]}s): ${chunks[i]}"
        else
            echo "----- $log (cargo exit $crc) -----"
            cat "$log"
            echo "----- end of $log -----"
            echo "wt-cargo suite: chunk $n FAILED (${failed_here[*]}) — $(wc -w <<< "${chunks[i]}") targets in ${wall}s (est ${chunk_est[i]}s): ${chunks[i]}"
        fi
    done

    # 5. Keep what this call measured for the next one, any worktree's.
    #    Written whole and renamed, so a concurrent reader never sees half.
    if [ "$n" -gt 0 ] && mkdir -p "$times_dir" 2>/dev/null; then
        local tmp
        if tmp=$(mktemp "$times.XXXXXX" 2>/dev/null); then
            for t in "${!est[@]}"; do printf '%s\t%s\n' "$t" "${est[$t]}"; done | sort > "$tmp"
            mv -f "$tmp" "$times" || rm -f "$tmp"
        fi
    fi
    if [ "$n" -gt 0 ] && [ "$(wt_suite_tree_key "$crate")" != "$key" ]; then
        echo "wt-cargo suite: WARNING — the tree changed while this call ran (an edit, or a test that writes into the tree); the next call starts the suite over" >&2
    fi
    if [ "$stop_rc" -ne 0 ]; then
        return "$stop_rc"
    fi

    # 6. The tally.
    local passed=0 left=0 left_est=0
    local -a failed=()
    for t in "${targets[@]}"; do
        case "${result[$t]:-}" in
            pass) passed=$((passed + 1)) ;;
            fail) failed+=("$t") ;;
            *) left=$((left + 1)); left_est=$((left_est + ${est[$t]:-$dflt})) ;;
        esac
    done
    if [ "$left" -gt 0 ]; then
        local why="at its ${budget}s budget so it ends inside the ten-minute window"
        [ -z "$stopped_at" ] || why="at $stopped_at, above"
        echo "wt-cargo suite: $left of $total test targets remain on this tree (about ${left_est}s) — this call stopped $why. NOT GREEN YET: run wt-cargo suite $crate again."
    fi
    if [ "${#failed[@]}" -gt 0 ]; then
        echo "suite result: FAILED. $passed of $total test targets passed; failed: ${failed[*]}"
        return 101
    fi
    if [ "$left" -gt 0 ]; then
        return 75
    fi
    echo "suite result: ok. $total of $total test targets passed on this tree ($key)"
    return 0
}
