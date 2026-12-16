#!/usr/bin/env bash
# export-tenant — write an instance's live registries back onto its
# tenant repo as ONE branch, export/<instance>/<tenant-main-sha12>, and
# never onto main.
#
#   export-tenant.sh <instance>
#
# WHY IT EXISTS (backlog 7be8a3ea, design 77e36e73 decided by David
# 2026-11-14, folding 2f6eb50d). The instance is the truth (design
# e187198f): an operator's edit in /it/registry lives in the instance and
# nowhere else until something writes it into the tenant repo, and the
# repo is what bootstraps the next instance. Measured 2026-09-25 and
# 2026-09-27: `boss tenant export` of prod into a fresh clone of
# david/algedonic-llc changed 13 of 15 seed files. The only way back was
# an operator running the export and pushing what it wrote — and David,
# 2026-10-18: a hand-run ops command is a BOSS coverage gap. A verb gives
# the run its packet, its output and its effect line.
#
# WHAT IT WRITES — ONE BRANCH, NEVER MAIN (design decision 1). The
# branch's one commit sits on tenant main and changes only the seed files
# whose ROWS the instance holds differently: the comparison is
# tenant-rows.py's, the normaliser publish-tenant's plan uses (decision
# 4), so an export and a publish plan never disagree about whether a row
# differs, and a file whose rows agree keeps every byte a person wrote —
# comments, order, quoting. The export touches only files it can read.
# A file the judge cannot place is HELD BACK and named, with every
# reason: a row the instance does not hold (a publish would insert it,
# so the export's rewrite would delete a row a person wrote), a declared
# row that differs with no publish base to say who moved it, a live row
# that may be a platform default, and classes declared in TOML, which
# the export renders as JSON. Today that is every file that differs —
# see INERT below.
# The branch reaches main only through merge-tenant-main — plan, an
# independent tenant-reviewer's release of the exact plan bytes, then
# David's passkey (decision 3) — so nothing here asks for an approval: it
# cannot change what the next instance boots from.
#
# NOTHING TO EXPORT IS NOT A BRANCH (decision 2). An instance that agrees
# with tenant main row by row pushes nothing, and a second run on the
# same state finds the branch already holding this export and pushes
# nothing. A branch of that name holding anything else is REFUSED, never
# moved: it may be under review, and a reviewer's release binds its sha.
#
# INERT UNTIL ITS INPUTS EXIST (review ab386e53 on car 4739d541). The
# first cut adopted every file whose declared rows all existed live, so
# the platform's own default locations (loc-hq, loc-field-default,
# loc-remote-default — seeded on every instance) rode the branch beside
# the tenant's one, and a row the repo had moved on since the publish was
# overwritten by the instance's older one. Design 77e36e73's Q1 drops an
# unchanged baseline row and Q2 keeps a repo-ahead row, and its car
# order puts both inputs BEFORE this verb: (a) the tenant main sha on the
# publish stamp, the base the three-way rule reads, and (b) the
# tenant-owned-rows filter and that rule. Until they land, tenant-rows.py
# holds every file that differs and names what it waits for, so a run
# reads the instance, prints what differs and why, and pushes nothing:
# the branch-writing below is reached only once the judge can adopt, and
# the car that teaches it re-qualifies it with its own fixture.
#
# THE BRANCH'S AUTHOR IS THIS VERB'S REQUEST (design 77e36e73 car c2):
# no agent-run builds it, so ops-runner verify_review accepts as the
# merge's source the export-tenant request whose runner-recorded effect
# is this script's last line below, `<repo> <branch> is <commit>`, for
# exactly the branch and commit the merge plan names. An "already held"
# run pushed nothing and authors nothing. NOT THIS CAR: the triggers —
# after every publish-tenant read-back, and a daily clock rule.
#
# THE BOUND IS BY CONSTRUCTION. The repo and ref are the instance's own
# `tenant_repo` / `tenant_ref` from infra/cluster/instances.toml, never a
# parameter; the door is BOSS_JOBS_URL from /etc/boss/sor.env
# (infra/lib/sor.sh, no fallback), and an instance outside the system of
# record's namespace is refused rather than exported from the wrong
# registries. The URL and credential are merge-tenant-main's (the
# converge's forgejo remote with the repo path replaced, as the
# checkout's owner), every git message is redacted, the push names
# exactly refs/heads/$BRANCH with a lease that it does not yet exist, and
# the branch is read back afterwards.
#
# Exit 78 is a refusal (the request was wrong or is no longer true);
# exit 1 is a step that genuinely failed.
set -uo pipefail

ME=export-tenant
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# The checkout whose `forgejo` remote the tenant URL derives from — the
# one the ops runner hands its verbs (BOSS_OPS_CHECKOUT), else this one;
# a test names a fixture's. merge-tenant-main.sh's rule, read the same way.
REMOTE_OF="${BOSS_TENANT_REMOTE_OF:-${BOSS_OPS_CHECKOUT:-$(cd "$HERE/../.." && pwd)}}"
CLI="${BOSS_CLI:-boss}"
export GIT_TERMINAL_PROMPT=0

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }
fail() { echo "$ME: FAILED — $*" >&2; exit 1; }

# AS THE CHECKOUT'S OWNER, BEFORE ANY GIT — merge-tenant-main.sh's rule
# (review F2 of car 85b7b55f): the runner runs verbs as root, and the
# forge credential is the owner's helper, which root does not hold.
if [ "$(id -u)" = 0 ] && [ -z "${BOSS_EXPORT_TENANT_AS_OWNER:-}" ]; then
    owner="${BOSS_TENANT_CHECKOUT_OWNER:-}"
    if [ -z "$owner" ]; then
        owner=$(stat -c %U "$REMOTE_OF") || fail "cannot read the owner of $REMOTE_OF — the forge credential is that account's, and root holds none"
    fi
    [ -n "$owner" ] && [ "$owner" != UNKNOWN ] \
        || fail "cannot resolve the owner of $REMOTE_OF (stat says '$owner') — the forge credential is that account's, and root holds none"
    if [ "$owner" != root ]; then
        owner_home=$(getent passwd "$owner" | cut -d: -f6) \
            || fail "cannot read the home of $owner — its git config holds the forge credential"
        exec runuser -u "$owner" -- env HOME="${owner_home:-/}" PATH="$PATH" \
            BOSS_EXPORT_TENANT_AS_OWNER=1 bash "$HERE/$(basename "${BASH_SOURCE[0]}")" "$@"
    fi
fi

# shellcheck source=cluster-deploy-lib.sh
. "$HERE/cluster-deploy-lib.sh"
# shellcheck source=infra/lib/sor.sh
. "$HERE/../lib/sor.sh"

[ $# -eq 1 ] || refuse "usage: $ME <instance>"
INSTANCE="$1"
[[ "$INSTANCE" =~ ^[a-z][a-z0-9-]{0,30}$ ]] || refuse "'$INSTANCE' is not an instance name"

sor_require BOSS_JOBS_URL
DOOR="$BOSS_JOBS_URL"

# --- the instance, and the one the door reaches (publish-tenant.sh's read)
rows=$(bash "$HERE/../cluster/render-instance.sh" --instances) \
    || fail "render-instance.sh --instances could not read infra/cluster/instances.toml"
row=$(awk -F'\t' -v n="$INSTANCE" '$1 == n' <<< "$rows")
[ -n "$row" ] || refuse "no instance [$INSTANCE] in infra/cluster/instances.toml"
NAMESPACE=$(cut -f2 <<< "$row")
TENANT_REPO=$(cut -f7 <<< "$row")
REF=$(cut -f8 <<< "$row")
[ -n "$TENANT_REPO" ] && [ -n "$REF" ] \
    || refuse "instance [$INSTANCE] is image-sourced — it has no tenant_repo, so there is no tenant repo to export into"
ESTATE="$HERE/../estate/estate.toml"
sor_ns=$(sed -n -E 's#^sor_cluster_url = "https?://[^./]+\.([a-z0-9-]+)\.svc[^"]*"$#\1#p' "$ESTATE") \
    || fail "cannot read $ESTATE"
[ -n "$sor_ns" ] \
    || fail "$ESTATE spells no sor_cluster_url this script can read a namespace from — which instance the door reaches is unknown"
[ "$NAMESPACE" = "$sor_ns" ] \
    || refuse "instance [$INSTANCE] lives in namespace $NAMESPACE, and the machine door ($DOOR) reaches the system of record's instance in $sor_ns — exporting would write another instance's rows into $TENANT_REPO"
URL=$(tenant_repo_url "$REMOTE_OF" "$TENANT_REPO") \
    || fail "cannot derive the URL for $TENANT_REPO"

CLI_PATH=$(command -v "$CLI") || fail "the boss CLI ($CLI) is not on PATH"
CLI_SHA=$(sha256sum "$CLI_PATH" | cut -d' ' -f1)
[[ "$CLI_SHA" =~ ^[0-9a-f]{64}$ ]] || fail "cannot hash the boss CLI at $CLI_PATH"
ROWS="$HERE/tenant-rows.py"
python3 -c 'import tomllib' 2>/dev/null \
    || fail "python3 has no tomllib (3.11+) — the tree and the live registries cannot be compared row by row"

WORK=$(mktemp -d) || fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT
G="$WORK/t.git"
git init -q --bare "$G" || fail "cannot make a scratch repository"
g() { git --git-dir="$G" -c core.quotePath=false "$@"; }

# --- tenant main, and whether this export's branch is already there --------
if ! out=$(g fetch -q "$URL" "+refs/heads/$REF:refs/export/main" 2>&1); then
    fail "$TENANT_REPO@$REF could not be read with this host's credential: $(redact_url <<< "$out")"
fi
MAIN=$(g rev-parse refs/export/main) || fail "cannot read the sha of $TENANT_REPO@$REF"
BRANCH="export/$INSTANCE/${MAIN:0:12}"
[ "$BRANCH" != "$REF" ] || refuse "the export branch cannot be $REF itself"
# One read of both refs on the same connection: main's row is the control
# that the read worked, so an absent branch is a fact, not a dark answer.
if ! heads=$(git ls-remote "$URL" "refs/heads/$REF" "refs/heads/$BRANCH" 2>&1); then
    fail "$TENANT_REPO could not be listed: $(redact_url <<< "$heads")"
fi
main_now=$(awk -v r="refs/heads/$REF" '$2 == r { print $1 }' <<< "$heads")
[ "$main_now" = "$MAIN" ] \
    || fail "$TENANT_REPO $REF read ${main_now:-nothing} on the second read, not $MAIN — main moved, or the listing is not of this repo; nothing was exported"
HELD=$(awk -v r="refs/heads/$BRANCH" '$2 == r { print $1 }' <<< "$heads")

# --- the live registries, row by row against tenant main -------------------
mkdir "$WORK/tree" || fail "cannot make the tree directory"
g archive "$MAIN" | tar -x -C "$WORK/tree" || fail "cannot unpack $TENANT_REPO@$MAIN"
# NO LINK IN THE TREE, BEFORE ANYTHING WRITES INTO IT (review 78081665 on
# car 4739d541). The tenant tree is data this verb does not control, and
# git carries a symbolic link as a blob: unpacked and copied with cp -a,
# a link survives into the copy the export runs in, and the export writes
# each changed file with std::fs::write, which follows it — so a linked
# seed file or a linked seeds/ sent the write outside $WORK, as the
# checkout's owner, on a run the judge then held whole. The export also
# READS tenant.toml and seeds/rules.toml to keep their lines, so a link
# there could carry a file from this host onto the branch. Every path in
# the tree must be a plain file or a directory: the whole tree, not a
# list of what the CLI writes today, because that list is the CLI's and a
# copy of it here would drift. A tenant repo that needs a link anywhere
# is refused, named, and exported by no run until the link is gone.
links=$(cd "$WORK/tree" && find . -mindepth 1 ! -type f ! -type d -printf '%P\n' | sort) \
    || fail "cannot list the unpacked tree of $TENANT_REPO@$MAIN — whether it holds a link is unknown, and nothing was exported"
if [ -n "$links" ]; then
    n_links=$(grep -c . <<< "$links")
    named=$(head -n 20 <<< "$links" | paste -sd, -)
    [ "$n_links" -le 20 ] || named="$named, and $((n_links - 20)) more"
    refuse "$TENANT_REPO@$MAIN holds $n_links path(s) that are not a plain file or a directory ($named) — the export writes through a link, so it would write outside its scratch tree; the instance was not read, and nothing was exported. Replace each with the file it points at, and export again"
fi
cp -a "$WORK/tree" "$WORK/live" || fail "cannot copy the tree for the live read"
# Only the CLI's stdout is read; its stderr is the timestamped tracing log,
# kept and printed only when the call fails (publish-tenant.sh's rule).
exp_rc=0
report=$(cd "$WORK/live" && "$CLI" tenant export . --door "$DOOR" 2> "$WORK/export.err") || exp_rc=$?
if [ "$exp_rc" -ne 0 ]; then
    printf '%s\n' "$report" >&2; cat "$WORK/export.err" >&2
    fail "boss tenant export through $DOOR exited $exp_rc — the live registries were NOT read, and nothing was exported"
fi
printf '%s\n' "$report"
READ=$(sed -n -E 's/^  (added|changed|unchanged|skipped) +([^ ]+) +[0-9]+ row\(s\)$/\2/p' <<< "$report" | sort -u | paste -sd, -)
[ -n "$READ" ] \
    || fail "boss tenant export named no file it read (above) — which registries the live side holds is unknown, and an export that guessed would read as the instance agreeing"
judged=$(python3 -I "$ROWS" export "$WORK/tree" "$WORK/live" "$READ") \
    || fail "tenant-rows.py could not compare the tree with the live export (above)"
adopt=$(awk -F'\t' '$1 == "adopt" { print $2 }' <<< "$judged")
held=$(awk -F'\t' '$1 == "held" { print "  held back " $2 " — " $3 }' <<< "$judged")
[ -z "$held" ] || printf '%s\n' "$held"

if [ -z "$adopt" ]; then
    echo "$ME: $INSTANCE holds nothing this export may write onto $TENANT_REPO@$MAIN${held:+ (held back above)} — nothing exported, no branch pushed"
    exit 0
fi

# --- the branch's tree: main's, with the adopted files' live bytes --------
# Reached only once tenant-rows.py can adopt a file, which needs the
# publish base and the ownership filter (INERT, above): until then every
# run ends at the line before this. Built in an index from main's own tree, so a file the export did not
# adopt is main's blob exactly (an archive round-trip could drop a file
# an export-ignore attribute names).
export GIT_INDEX_FILE="$WORK/index"
g read-tree "$MAIN" || fail "cannot read $TENANT_REPO@$MAIN into an index"
cp -a "$WORK/tree" "$WORK/out" || fail "cannot copy the tree for the exported tree"
while read -r f; do
    [ -n "$f" ] || continue
    [ -f "$WORK/live/$f" ] || fail "tenant-rows.py adopted $f, which the export did not write"
    mkdir -p "$(dirname "$WORK/out/$f")" || fail "cannot make the directory of $f"
    cp "$WORK/live/$f" "$WORK/out/$f" || fail "cannot copy the export of $f"
    blob=$(g hash-object -w "$WORK/live/$f") || fail "cannot store the export of $f"
    g update-index --add --cacheinfo "100644,$blob,$f" || fail "cannot stage the export of $f"
done <<< "$adopt"
TREE=$(g write-tree) || fail "cannot write the export's tree"

# The branch must be one merge-tenant-main could land: a tree the check
# does not PASS is refused here, before anything is pushed.
check_rc=0
check=$(cd "$WORK/out" && "$CLI" tenant check . 2> "$WORK/check.err") || check_rc=$?
case "$check_rc" in
    0) : ;;
    1) printf '%s\n' "$check" >&2; cat "$WORK/check.err" >&2
       refuse "boss tenant check does not PASS on the exported tree $TREE — nothing was pushed; the instance holds rows its own tenant contract refuses (above)" ;;
    *) printf '%s\n' "$check" >&2; cat "$WORK/check.err" >&2
       fail "boss tenant check exited $check_rc without a verdict — the exported tree was NOT checked, and nothing was pushed" ;;
esac

if [ -n "$HELD" ]; then
    if ! out=$(g fetch -q "$URL" "+refs/heads/$BRANCH:refs/export/held" 2>&1); then
        fail "$TENANT_REPO $BRANCH could not be read: $(redact_url <<< "$out")"
    fi
    held_tree=$(g rev-parse "$HELD^{tree}") || fail "cannot read the tree of $BRANCH@$HELD"
    held_parent=$(g rev-parse "$HELD^1") || fail "cannot read the parent of $BRANCH@$HELD"
    if [ "$held_tree" = "$TREE" ] && [ "$held_parent" = "$MAIN" ]; then
        echo "$ME: $TENANT_REPO $BRANCH is $HELD — it already held this export, so nothing was pushed"
        exit 0
    fi
    refuse "$TENANT_REPO already has $BRANCH at $HELD, and it is not this export of $INSTANCE onto $MAIN — it may be under review, and a release binds its sha, so it is never moved. Land it through merge-tenant-main, or delete it, and export again"
fi

# --- the one commit, and the one push --------------------------------------
{
    echo "export-tenant: $INSTANCE's live registries onto $REF@${MAIN:0:12}"
    echo
    echo "boss tenant export through the machine door, compared with $TENANT_REPO@$MAIN"
    echo "row by row (infra/forge/tenant-rows.py, the publish plan's normaliser)."
    echo "Each file below is the export's bytes; every other file is main's."
    echo "A file is exported only when the judge placed every row that differs."
    echo
    awk -F'\t' '$1 == "adopt" { print "exported " $2 " — " $3 }' <<< "$judged"
    [ -z "$held" ] || { echo; printf '%s\n' "$held"; }
    echo
    echo "Lands on $REF only through merge-tenant-main: plan-a-tenant-merge, an"
    echo "independent tenant-reviewer's release, then a passkey (design 77e36e73)."
    echo "boss CLI sha256 $CLI_SHA"
} > "$WORK/msg" || fail "cannot write the commit message"
COMMIT=$(GIT_AUTHOR_NAME=export-tenant GIT_AUTHOR_EMAIL=export-tenant@ops-runner.invalid \
    GIT_COMMITTER_NAME=export-tenant GIT_COMMITTER_EMAIL=export-tenant@ops-runner.invalid \
    g commit-tree "$TREE" -p "$MAIN" -F "$WORK/msg") || fail "cannot write the export commit"
echo "$ME: pushing $COMMIT as $BRANCH on $TENANT_REPO (on $REF@$MAIN)"
if ! out=$(g push --force-with-lease="refs/heads/$BRANCH:" "$URL" "$COMMIT:refs/heads/$BRANCH" 2>&1); then
    fail "the forge refused the push of $BRANCH (a branch created since the read is refused here, not overwritten): $(redact_url <<< "$out")"
fi
# A forge answer is not a forge effect: read the branch back.
if ! back=$(git ls-remote "$URL" "refs/heads/$BRANCH" 2>&1); then
    fail "$BRANCH was pushed and could not be read back: $(redact_url <<< "$back")"
fi
now=$(cut -f1 <<< "$back")
[ "$now" = "$COMMIT" ] || fail "the push answered but $BRANCH reads ${now:-nothing}, not $COMMIT"
echo "$ME: $TENANT_REPO $BRANCH is $COMMIT"
