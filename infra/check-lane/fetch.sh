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
# A REFUSAL EXITS 0 and is handed over, because the receipt is the check
# container's to print and the cluster starts that container only after a
# clean exit here. Exit 78 is a volume nothing could be written to.
set -uo pipefail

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

[ -n "${CHECK_BRANCH:-}" ] || refuse "CHECK_BRANCH is not set"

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

# Main and the branch, blobless: the merge-base needs main's history, and
# the checkout fetches only the blobs of the one tree it builds.
stage=fetch
rm -rf "$SRC" && mkdir -p "$SRC" || refuse "could not make $SRC"
"${GIT[@]}" -C "$SRC" init -q && "${GIT[@]}" -C "$SRC" remote add origin "$FORGE_URL" \
    || refuse "could not initialise $SRC"
"${GIT[@]}" -C "$SRC" fetch -q --filter=blob:none origin \
    "+refs/heads/main:refs/remotes/origin/main" \
    "+refs/heads/$CHECK_BRANCH:refs/remotes/origin/check" \
    || refuse "could not fetch main and refs/heads/$CHECK_BRANCH from the forge"
head=$("${GIT[@]}" -C "$SRC" rev-parse --verify 'refs/remotes/origin/check^{commit}') \
    || refuse "fetched refs/heads/$CHECK_BRANCH but it is not a commit"
base=$("${GIT[@]}" -C "$SRC" merge-base refs/remotes/origin/main "$head") \
    || refuse "$CHECK_BRANCH@$head shares no history with main"
"${GIT[@]}" -C "$SRC" -c advice.detachedHead=false checkout -q "$head" \
    || refuse "could not check out $head"
hand_over
echo "check-lane: fetched $CHECK_BRANCH@$head, base $base"
