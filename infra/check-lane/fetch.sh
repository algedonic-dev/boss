#!/usr/bin/env bash
# check-lane/fetch.sh — the check lane's TRUSTED stage: fetch main and the
# pushed branch from the forge, pin the branch's head, and hand the tree
# to the stage that compiles and tests it (item 0ce148fc, design 71deb9bf
# decision 1; review 5857fe89 F2).
#
# WHY A STAGE OF ITS OWN. Fetching needs the forge credential and
# `cargo test` runs the branch's code, and while one container did both
# that code could read /etc/forge/token. Standing policy L4 keeps secrets
# out of a container that runs branch code. So this script is the `fetch`
# init container, the ONE holder of the credential mount; it has exited
# before the `check` container, which has no such mount, is started.
#
# WHAT RUNS HERE is main's only: this file is compiled into the `boss`
# binary beside run.sh, and nothing of the branch is executed. A checkout
# writes the branch's files and runs none of them: a fresh repository has
# no hooks and no filter the tree could name.
#
# WHAT IS HANDED OVER, on the volume both stages mount: the checkout at
# src/, and source.json (head, base, seconds, or the refusal and its
# stage). The credential is not among it: git reads the token through a
# helper given on the command line, which is written to no config, and
# which answers for the forge's own host and no other; the image's and the
# account's git config are not read, so no helper there can store it and no
# filter there runs on a file the branch names; and the remote's URL is
# refused when it carries a username. the_fetch_stage_hands_over_no_credential
# (check.rs) runs this file against a forge that asks for one and reads
# every file it leaves.
#
# NOTHING GIT PRINTS LEAVES THIS SCRIPT (review 860c4f48 F1): git is given
# the credential, so its words may hold it. They used to go out masked, but
# the mask was a second read of a file that rotates, and a value that had
# changed or could not be read let them through. So git's output is kept in
# a variable and never printed. A refusal says what was asked for, git's
# exit, and a reason in this file's own words (why). The two shas handed
# over are git's, and only in a sha's shape (sha_of).
# nothing_git_prints_leaves_the_fetch_stage (check.rs) holds it.
#
# A REFUSAL EXITS 0 and is handed over, because the receipt is the check
# container's to print and the cluster starts that container only after a
# clean exit here. Exit 78 is a volume nothing could be written to.
set -uo pipefail
# No trace either: the shell's or git's would write down what they handle.
set +x
unset "${!GIT_TRACE@}" GIT_CURL_VERBOSE
# `why` reads git's English.
export LC_ALL=C

started=$(date +%s)
WORK=${CHECK_WORK:-/check-target}
SRC=$WORK/src
HANDOVER=$WORK/source.json
TOKEN=${CHECK_FORGE_TOKEN:-/etc/forge/token}
REPOSITORY=${CHECK_FORGE_REPOSITORY:-/check-config/forge-repository}
head="" base="" stage=start

hand_over() { # [reason]
    jq -nc --arg head "$head" --arg base "$base" --arg stage "$stage" \
        --arg reason "${1:-}" --argjson seconds "$(( $(date +%s) - started ))" \
        '{head: $head, base: $base, seconds: $seconds, stage: $stage, reason: $reason}' \
        > "$HANDOVER" || exit 78
}

refuse() { # <reason>
    echo "check-lane: REFUSED at $stage: $1" >&2
    hand_over "$1"
    exit 0
}

# The known reason git's output shows, in fixed words: every line here is
# printed as it stands, and none carries a piece of what was read.
why() { # <git's output>
    case "$1" in
        *"couldn't find remote ref"*) echo "the forge has no such ref" ;;
        # git 2.51 changed the words (the second shape), and 2.54 says only
        # the third, which git keeps for a name collision; GitHub's runners
        # carry the new ones, the lane's image an older one (backlog 317074a4).
        *"cannot lock ref"*"exists; cannot create"* | \
        *"fetching ref "*" failed: refname conflict"* | \
        *"some local refs could not be updated; try running"*) echo "two ref names collide" ;;
        *"Authentication failed"* | *"could not read Username"* | \
        *"could not read Password"* | *"returned error: 40"[13]*) echo "the credential was refused" ;;
        *"does not appear to be a git repository"* | *"repository '"*"' not found"*) echo "no such repository" ;;
        *"timed out"*) echo "it timed out" ;;
        *"Could not resolve host"* | *"Failed to connect"* | *"Couldn't connect"*) echo "the forge was not reached" ;;
        *"No space left on device"*) echo "the volume is full" ;;
        *) echo "unclassified" ;;
    esac
}

# Run git in the checkout, or refuse with what it was for.
run_git() { # <the refusal> <git argument>...
    local refusal=$1 said rc
    shift
    said=$("${GIT[@]}" -C "$SRC" "$@" 2>&1)
    rc=$?
    [ "$rc" -eq 0 ] || refuse "$refusal: git exited $rc: $(why "$said")"
}

# The sha git answers with, into `sha`, or refuse. Anything else it says is
# dropped, whatever its exit.
sha_of() { # <the refusal> <git argument>...
    local refusal=$1 rc
    shift
    sha=$("${GIT[@]}" -C "$SRC" "$@" 2>/dev/null)
    rc=$?
    [ "$rc" -eq 0 ] && [[ $sha =~ ^([0-9a-f]{40}|[0-9a-f]{64})$ ]] \
        || refuse "$refusal: git exited $rc"
}

[ -n "${CHECK_BRANCH:-}" ] || refuse "CHECK_BRANCH is not set"

# WHAT EACH CHECK NEEDS OF THE HISTORY (item 7bfa8db1, run 31908d27). The
# tests read the one tree checked out, so old file contents are left at the
# forge. A pre-flight's lints read history: a-deleted-manifest-leaves-no-
# object.sh reads each manifest the tree ever deleted, and one git cannot
# show it, it takes for a file that declared nothing, and passes. The check
# container has no credential to ask for one later, so all of it comes now.
case "${CHECK_KIND:-}" in
    tests) FILTER=(--filter=blob:none) ;;
    pre-flight) FILTER=() ;;
    *) refuse "CHECK_KIND '${CHECK_KIND:-}' is no check this lane knows" ;;
esac

# The forge the gate clones from, read where the gate reads it: the
# `forge-repository` key of the converged gate-runner-script ConfigMap,
# which the converge derives from infra/estate/estate.toml.
stage=forge
FORGE_URL=$(cat "$REPOSITORY" 2>/dev/null) \
    || refuse "cannot read the declared forge repository"
[ -n "$FORGE_URL" ] || refuse "the declared forge repository is empty"
case "$FORGE_URL" in
    *://*@*) refuse "the declared forge repository carries a username, which the checkout would keep" ;;
esac
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
GIT=(git)
host=${FORGE_URL#*://}
host=${FORGE_URL%%://*}://${host%%/*}
if [ -r "$TOKEN" ]; then
    GIT+=(-c "credential.$host.helper=!f() { echo username=x-access-token; echo \"password=\$(cat '$TOKEN')\"; }; f")
fi

# Main and the branch: the merge-base needs main's history. For the tests
# the checkout then fetches only the blobs of the one tree it builds.
# `--refmap=` WRITES THE TWO REFS NAMED AND NO OTHER. Without it git also
# writes the branch's usual tracking ref, and builders push `check/<run>`:
# origin/check cannot be a ref and hold origin/check/<run> as well, so the
# first real checks were all refused here (backlog 87986fe5).
stage=fetch
rm -rf "$SRC" && mkdir -p "$SRC" || refuse "could not make $SRC"
run_git "could not initialise $SRC" init -q
run_git "could not initialise $SRC" remote add origin "$FORGE_URL"
run_git "could not fetch refs/heads/main and refs/heads/$CHECK_BRANCH from the forge" \
    fetch -q --refmap= ${FILTER[@]+"${FILTER[@]}"} origin \
    "+refs/heads/main:refs/remotes/origin/main" \
    "+refs/heads/$CHECK_BRANCH:refs/remotes/origin/check"
sha_of "fetched refs/heads/$CHECK_BRANCH but it is not a commit" \
    rev-parse --verify 'refs/remotes/origin/check^{commit}'
head=$sha
sha_of "$CHECK_BRANCH@$head shares no history with main" \
    merge-base refs/remotes/origin/main "$head"
base=$sha
# For the tests this asks the forge again, for the tree's own files.
run_git "could not check out $head" -c advice.detachedHead=false checkout -q "$head"
hand_over
echo "check-lane: fetched $CHECK_BRANCH@$head, base $base"
