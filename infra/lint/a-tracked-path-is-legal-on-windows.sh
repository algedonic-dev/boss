#!/usr/bin/env bash
# a-tracked-path-is-legal-on-windows.sh — every path the tree tracks is
# one a Windows checkout can write.
#
# WHY THIS EXISTS (backlog c3f7f0e4, 2026-11-01; built 2026-12-02).
# The pool bundle landed fifteen files named after their pools —
# infra/platform/pools/host:w-1.toml, robots:opus.toml, disk:ci-
# workspaces.toml — because the loader required a file's stem to equal
# the row's name, and pool names carry a colon. NTFS refuses a colon in
# a file name, so `git clone` of the public mirror on Windows ends with
# a working tree it cannot check out: not one file missing, the whole
# repository unusable. BOSS is OSS and meant to be approachable to a new
# user (David, 2026-09-17), and nothing in the gate looked at a PATH,
# only at what files say. The pools now spell `:` as `+` in a file name
# (boss_jobs::pools::pool_file_stem); this lint keeps the next such
# name out of the tree, whatever directory it lands in.
#
# THE RULE. No tracked path carries a character Windows refuses in a
# file name: < > : " | ? * \ or a control character. Read from
# `git ls-files` with core.quotePath off, so a non-ASCII name prints as
# itself; git still C-quotes a name holding `"`, `\` or a control
# character, and the quote it adds is itself a refused character, so
# such a name is caught either way.
#
# An earlier attempt at this lint (branch fix/portable-pool-bundle-
# filenames, gate 7cb56208, 2026-11-26) printed no `scanned` line, and
# the pin a_lint_that_scanned_nothing_is_red.rs refused it by name:
# this one counts the paths it read (lib/scanned.sh).
#
# EXIT STATUS (house style, infra/lint/lib/git-answer.sh):
#   0  every tracked path is legal on Windows
#   1  a path is not — each named, the author's to fix
#   3  git could not list the tree — a fact about the MACHINE; never clean
#
# USAGE
#   infra/lint/a-tracked-path-is-legal-on-windows.sh
#   infra/lint/a-tracked-path-is-legal-on-windows.sh --self-test
set -uo pipefail

NAME="a-tracked-path-is-legal-on-windows"
LINT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=infra/lint/lib/scanned.sh
. "$LINT_DIR/lib/scanned.sh" || exit 3
# shellcheck source=infra/lint/lib/git-answer.sh
. "$LINT_DIR/lib/git-answer.sh" || exit 3
cd "$LINT_DIR/../.." || exit 1

# True when the path holds a character a Windows file name refuses.
refused_on_windows() { # path
    case "$1" in
        *[\<\>:\"\|\?\*\\]*) return 0 ;;
        *[[:cntrl:]]*) return 0 ;;
    esac
    return 1
}

# --- self-test ---------------------------------------------------------
# Runs on every invocation: a pattern that stopped matching passes every
# path, and only a name it must refuse tells that from a clean tree.
self_test() {
    local p
    for p in 'infra/platform/pools/host+w-1.toml' 'docs/design/a-b_c.d.md' 'apps/web/src/[id]/page.svelte' 'naïve.txt'; do
        if refused_on_windows "$p"; then
            echo "$NAME: self-test FAILED — a legal path was refused: $p" >&2
            return 1
        fi
    done
    for p in 'infra/platform/pools/host:w-1.toml' 'a<b' 'a>b' '"a\"b"' 'a|b' 'a?b' 'a*b' 'a\b' "$(printf 'a\tb')"; do
        if ! refused_on_windows "$p"; then
            echo "$NAME: self-test FAILED — passed a path Windows refuses: $p" >&2
            return 1
        fi
    done
    echo "$NAME: self-test ok — a plus, brackets and non-ASCII pass; a colon, < > \" | ? * \\ and a tab are each refused"
}

if [ "${1:-}" = "--self-test" ]; then self_test; exit $?; fi
self_test || exit 1

# --- the tree ----------------------------------------------------------
paths="$(git_answer "$NAME" 0 -c core.quotePath=false ls-files)" || exit $?

scanned=0
findings=0
while IFS= read -r path; do
    [ -n "$path" ] || continue
    scanned=$((scanned + 1))
    if refused_on_windows "$path"; then
        findings=$((findings + 1))
        echo "$NAME: $path" >&2
    fi
done <<EOF
$paths
EOF

if [ "$findings" -gt 0 ]; then
    cat >&2 <<'MSG'

FAIL — the path(s) above carry a character a Windows file name refuses
(< > : " | ? * \ or a control character). git on Windows cannot check
them out, and a clone of the public mirror fails for the whole tree, not
for one file (backlog c3f7f0e4). Rename the file; when its name spells a
registry key, spell the key's refused character in the file name the
way the pool bundle does (`:` as `+`, boss_jobs::pools::pool_file_stem)
and teach the loader that spelling.
MSG
    exit 1
fi

lint_scanned "$NAME" "$scanned" "tracked path(s)"
echo "$NAME: ok — every tracked path is legal on Windows"
exit 0
