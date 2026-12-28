#!/usr/bin/env bash
# cluster-deploy-lib — the parts of the cluster converge that decide
# WHERE the cluster lands, as functions a stub kubectl can exercise.
# Sourced by cluster-deploy-runner.sh; tested by
# infra/lint/the-converge-rolls-back-to-a-named-build.sh on every gate.
#
# WHY. On 2026-09-05 a head bricked its boot and the runner's guard
# fired correctly — then rolled back to PRE_REV, the revision its own
# `kubectl apply` had just created from the manifest's literal image
# tag: a month-old build whose jobs API cannot start against today's
# registry. The cluster stayed dark for four hours on a "rollback" that
# rolled to the wrong place (packet: the converge rolls back to the
# manifest's placeholder). CLAUDE.md §Diagnosis: "roll back" is a
# TARGET, not a verb. The target is the last CONVERGED build — the sha
# the runner itself stamps after every successful roll — named by image,
# verified Ready.
#
# Two more things follow from the same night. The manifest's image
# field is a placeholder the apply step used to put on the cluster for
# the seconds between apply and patch — a dark window on an old build
# on every converge; `manifests_with_image` writes the converged sha
# into the applied copy instead, so the apply never changes what runs.
# And a head that cannot even find what its launcher sources should
# never reach the cluster: `image_boots` runs the image's own launcher
# check before anything is applied.

# The machine token's one shell reader — sourced when it is beside this
# lib, and only defines functions. answer_converge_requests and
# tenant_check_alert say what it is for; a copy of this lib with no
# reader in reach (a test's scratch tree) sends exactly as before.
# shellcheck source=infra/lib/secret-header.sh
if [ -r "$(dirname "${BASH_SOURCE[0]}")/../lib/secret-header.sh" ]; then . "$(dirname "${BASH_SOURCE[0]}")/../lib/secret-header.sh"; fi

# THE CONVERGE APPLIES `*.yaml` AND NOTHING ELSE — one definition, two
# readers (backlog e37a833d).
#
# `manifests_with_image` stages the apply directory with
# `cp "$src"/*.yaml`, so a manifest committed as `.yml` or `.json`, filed
# in a subdirectory, or named with a leading dot is in the tree,
# reviewed, merged — and never reaches the cluster. Nothing said so: no
# lint, no converge warning, and `kubectl apply` has no `--prune`, so
# nothing downstream can see the omission either. That is a change that
# looks delivered and is not, and it is indistinguishable from a manifest
# that has merely not converged YET.
#
# `.yaml` stays the only legal name rather than the converge widening,
# because SEVEN readers derive "what the tree declares to the cluster"
# from this directory, each with its own `*.yaml` (undeclared-objects.sh,
# check-manifests-applied.sh, the orphan lint's properties A and B,
# a-workload-declares-the-user-it-runs-as.sh, timers-leave-a-packet.sh
# twice, and this function). Widening leaves all seven free to disagree
# about the set; refusing makes `*.yaml` select the WHOLE directory, so
# they are equal by construction instead of by seven edits or seven pins
# (CLAUDE.md §9a prefers the collapse).
#
# manifests_the_converge_ignores DIR
#   Print every entry of DIR that `cp "$DIR"/*.yaml` would leave behind,
#   one path per line. Nothing printed = the converge applies the whole
#   directory. `*.md` is documentation and not a declaration, so it is
#   the one thing deliberately not applied; everything else — `.yml`,
#   `.json`, a nested directory, a dotfile that `*` never expands onto —
#   is something the apply drops on the floor.
#
#   Read by infra/lint/a-manifest-the-converge-ignores-is-refused.sh,
#   which is how this never fires in a converge: it fails the gate first.
manifests_the_converge_ignores() {
    local dir="$1"
    # A SUBSHELL, so `shopt` does not leak into the runner that sources
    # this. dotglob is on because `*.yaml` never expands onto a leading
    # dot: `.boss.yaml` ENDS in .yaml and is still not applied, which is
    # the spelling that survives a naive fix.
    (
        shopt -s nullglob dotglob
        local entry
        for entry in "$dir"/*; do
            case "${entry##*/}" in
                .*) printf '%s\n' "$entry"; continue ;;
            esac
            # A nested directory is the same defect: neither the `cp` nor
            # `kubectl apply -f <dir>` recurses.
            if [ -d "$entry" ]; then
                printf '%s\n' "$entry"
                continue
            fi
            case "$entry" in
                *.yaml | *.md) continue ;;
                *) printf '%s\n' "$entry" ;;
            esac
        done
    )
}

# deposit_config_render K NAMESPACE TEMPLATE OUTPUT RENDERER RECEIPT
# The deployment already owns its endpoint, account and SSH host pin.
# Read only the two named nonsecret objects through the existing operator
# adapter (877ad378). The first pass migrates literal CronJob inputs into
# its ConfigMap; later passes reread the same data. No Secret, grant or
# executable command is read or inferred. A failed read leaves no apply
# manifest or positive receipt, and the runner aborts before any apply.
deposit_config_render() {
    local k="$1" ns="$2" template="$3" output="$4" renderer="$5" receipt="$6" dir
    dir=$(mktemp -d) || return 2
    if ! $k get configmap break-glass-deposit-known-hosts -n "$ns" -o json > "$dir/cm.json" \
        || ! $k get cronjob boss-break-glass-deposit -n "$ns" -o json > "$dir/cron.json"; then
        echo 'deposit-config: REFUSED — required deployment config could not be read; nothing staged' >&2
        rm -rf "$dir"
        return 2
    fi
    if ! bash "$renderer" "$template" "$dir/cm.json" "$dir/cron.json" "$ns" "$output" "$receipt"; then
        rm -rf "$dir"
        return 2
    fi
    rm -rf "$dir"
}

# The same existing operator write door, stdin enabled. No new authority:
# it already applies these two objects. The helper makes both conditional
# and excludes them from the ordinary apply that follows.
deposit_config_apply() {
    bash "$(dirname "${BASH_SOURCE[0]}")/../cluster/apply-deposit-config.sh" "$@"
}

# Isolate claims before ordinary apply. Existing claims are audit-only;
# the caller creates absent claims individually and never resizes a PVC.
standalone_pvc_preserve() {
    local k="$1" directory="$2" receipt="$3"
    local roster=()
    if [ -n "${RENDER_DIR:-}" ]; then
        roster=(--rendered "$RENDER_DIR")
    fi
    python3 -B "$REPO/infra/forge/standalone-pvc.py" "$directory" --stage "$k" \
        --originals "$REPO/infra/cluster/manifests" "${roster[@]}" --receipt "$receipt"
    if declare -F run_summary_note >/dev/null; then
        local refusal
        while IFS= read -r refusal; do
            run_summary_note "$refusal"
        done < <(jq -r --arg instance "${directory##*/}" '.[] |
            select(.apply_state == "held_back_stage_refusal" or .apply_state == "stage_refusal") |
            "standalone PVC stage refused: instance \($instance), \(.namespace // "unknown")/\(.claim // "unknown"): \(.reason)"' "$receipt")
    fi
    local writeback
    writeback="${receipt%.receipt.json}.writeback.json"
    if ! bash "$REPO/infra/forge/pvc-tree-writeback.sh" "$receipt" converge "$writeback"; then
        jq -n --slurpfile observations "$receipt" \
            '{outcomes:[{state:"recording_debt",reason:"writeback helper failed; no recording claimed",observations:$observations[0]}],transport_records:[]}' > "$writeback"
        echo 'standalone-pvc: write-back recording debt remains; staged claim preservation is independent' >&2
    fi
    if declare -F run_summary_note >/dev/null; then
        local debt
        while IFS= read -r debt; do
            run_summary_note "$debt"
        done < <(jq -r '.outcomes[] |
            select(.state == "recording_debt" and .observation.affected_claims_complete == false) |
            .observation as $claim | $claim.rendered_roster_refusals[]? |
            "standalone PVC write-back deferred for \($claim.namespace)/\($claim.claim) with unreadable rendered instance \(.instance)"' "$writeback")
    fi
    if declare -F run_summary_json_file >/dev/null; then
        local all="$APPLY_DIR/standalone-pvc-all.json"
        if jq -s 'add' "$APPLY_DIR"/standalone-pvc-*.receipt.json > "$all"; then
            run_summary_json_file standalone_pvc "$all"
        else
            echo 'standalone-pvc: combined receipt unread; per-instance receipts retained' >&2
        fi
        if jq -s '{outcomes:[.[].outcomes[]],transport_records:[.[].transport_records[]]}' \
            "$APPLY_DIR"/standalone-pvc-*.writeback.json > "$APPLY_DIR/standalone-pvc-writebacks.json"; then
            run_summary_json_file pvc_tree_writeback "$APPLY_DIR/standalone-pvc-writebacks.json"
        else
            echo 'standalone-pvc: combined writeback unread; recording debt receipts retained' >&2
        fi
    fi
}

# kubectl create --dry-run=client -o json emits one document per input
# YAML object, not a List. Count the COMPLETE producer sequence against
# the source before making one canonical typed envelope (877ad378).
deposit_config_source() {
    local template="$1" documents="$2" output="$3" expected tmp
    expected=$(awk '/^kind: / { n++ } END { print n+0 }' "$template")
    [ "$expected" -gt 0 ] || return 2
    tmp=$(mktemp) || return 2
    if ! jq -s --argjson expected "$expected" '
        if length == $expected and all(.[];
          type == "object" and (.apiVersion | type == "string" and length > 0)
          and (.kind | type == "string" and length > 0)
          and (.metadata.name | type == "string" and length > 0))
        then {apiVersion:"v1",kind:"List",items:.}
        else error("deposit-config: incomplete client conversion") end
    ' "$documents" > "$tmp"; then
        echo 'deposit-config: REFUSED — incomplete client conversion; nothing staged' >&2
        rm -f "$tmp"
        return 2
    fi
    mv "$tmp" "$output"
}

# moving_pulls_if_absent FILE...
#   Print `FILE: IMAGE` for every container that declares
#   `imagePullPolicy: IfNotPresent` over a MOVING reference — untagged or
#   `:latest`, the two the API server itself defaults to `Always`.
#   Nothing printed = every such container names a tag or digest a node
#   can answer from its own store without running a stale build.
#
#   WHY (review f2dbaa66 of car 507392c5, backlog dafb35b4). IfNotPresent
#   is right on an immutable reference and wrong on a moving one: a node
#   holding an older `:latest` runs it and never asks the registry. The
#   conductor declared IfNotPresent over its committed `:latest`
#   placeholder on the promise that the converge always rewrites the
#   tag, and the stamp-less arm below (first converge, a recovered host)
#   does not. One manifest's promise is not a mechanism; this is.
#
#   Read per container, by indentation: a `- ` item opens a block, and
#   `image:` / `imagePullPolicy:` count only at that block's own key
#   depth, in either order, so a sibling's or a nested list's keys are
#   never attributed to it. Comments and blank lines are skipped.
moving_pulls_if_absent() {
    awk -v q="'" '
    function judge(i,   img, n, seg) {
        if (pol[i] != "IfNotPresent" || ref[i] == "") return
        img = ref[i]
        if (img ~ /@sha256:/) return
        n = split(img, seg, "/")
        if (seg[n] !~ /:/ || seg[n] ~ /:latest$/) print file ": " img
    }
    function close_above(d) { while (top > 0 && depth[top] > d) { judge(top); top-- } }
    function key(d, s,   k, v) {
        if (top == 0 || depth[top] != d) return
        if (!match(s, /^[A-Za-z][A-Za-z0-9_]*:/)) return
        k = substr(s, 1, RLENGTH - 1); v = substr(s, RLENGTH + 1)
        sub(/[ \t]+#.*$/, "", v); gsub(/^[ \t]+/, "", v); gsub(/[ \t]+$/, "", v)
        gsub(/"/, "", v); gsub(q, "", v)
        if (k == "image") ref[top] = v
        else if (k == "imagePullPolicy") pol[top] = v
    }
    FNR == 1 { close_above(-1); file = FILENAME }
    /^[ \t]*#/ || /^[ \t]*$/ { next }
    /^---/ { close_above(-1); next }
    {
        match($0, /^ */); d = RLENGTH; s = substr($0, d + 1)
        close_above(d)
        if (s == "-" || substr(s, 1, 2) == "- ") {
            top++; depth[top] = d + 2; ref[top] = ""; pol[top] = ""
            key(d + 2, substr(s, 3))
        } else {
            key(d, s)
        }
    }
    END { close_above(-1) }
    ' "$@"
}

# manifests_with_image SRC_DIR DST_DIR REGISTRY TAG
#   Copy the manifests, rewriting the boss image tag to TAG so the
#   apply carries the build that is already converged. TAG "none"
#   (first ever converge, or a host whose stamp is gone) leaves the
#   files untouched — so a committed placeholder is what that apply
#   runs, and the refusal below is what keeps it immutable.
#
#   REFUSES, before it copies anything, a directory it could only partly
#   apply: a converge that applies 20 of 21 manifests and exits 0 claims
#   a convergence it did not perform. Refusing is self-clearing (rename
#   the file to `.yaml`) and loud, where the old behaviour was silent.
#
#   REFUSES, after the rewrite and before any apply, a staged container
#   that would pull a moving tag only if absent (moving_pulls_if_absent),
#   on BOTH arms, and removes what it staged: the runner is `set -e`, so
#   the converge stops with nothing applied and no stamp written.
manifests_with_image() {
    local src="$1" dst="$2" registry="$3" tag="$4" ignored
    ignored=$(manifests_the_converge_ignores "$src")
    if [ -n "$ignored" ]; then
        echo "cluster-deploy-runner: REFUSING to stage $src — the apply copies *.yaml only, so these would never reach the cluster:" >&2
        printf '%s\n' "$ignored" | sed 's/^/  /' >&2
        echo "  Rename each to .yaml (the only name the converge applies), or move it out of the manifests directory." >&2
        echo "  Nothing was staged: a partial apply directory reads as a full convergence." >&2
        return 1
    fi
    mkdir -p "$dst"
    cp "$src"/*.yaml "$dst"/ || return 1
    local f moving
    if [ "$tag" != "none" ]; then
        for f in "$dst"/*.yaml; do
            sed -i -E "s#(image: ${registry}):[A-Za-z0-9._-]+#\1:${tag}#g" "$f"
        done
    fi
    moving=$(moving_pulls_if_absent "$dst"/*.yaml) || return 1
    if [ -n "$moving" ]; then
        echo "cluster-deploy-runner: REFUSING to stage $src with stamp $tag — these containers declare imagePullPolicy: IfNotPresent over a moving tag, so a node holding an older build under it would run that build without asking the registry:" >&2
        printf '%s\n' "$moving" | sed 's/^/  /' >&2
        echo "  Name an immutable build (a short-sha tag or @sha256 digest), or drop the policy so the API server defaults it to Always." >&2
        echo "  Nothing was staged: the converge applies nothing and writes no stamp." >&2
        for f in "$src"/*.yaml; do rm -f "$dst/${f##*/}"; done
        return 1
    fi
}

# image_boots DOCKER IMAGE
#   The image's launcher checks itself (services-launcher.sh --check:
#   every file it sources is beside it). Non-zero = do not roll it.
image_boots() {
    local docker="$1" image="$2"
    $docker run --rm --entrypoint /usr/local/bin/boss-launch "$image" --check
}

# One bounded, credential-free health read per tick of the roll. The old
# pod can still answer after the patch, so only the candidate's 200 is
# recovery evidence. The epoch is an observation from the forge.
roll_window_probe() {
    local url="$1" head="$2" budget="$3" dir="${4:-.}" deadline
    deadline=$((SECONDS + budget))
    local response tick serving
    while [ "$SECONDS" -lt "$deadline" ]; do
        [ -d "$dir" ] || return 1
        tick=$SECONDS
        if response=$(curl -q -s --noproxy '*' --max-time 1 --max-filesize 16384 -w '\n%{http_code}' \
            "$url/api/jobs/health"); then
            case "${response##*$'\n'}" in
                401 | 403) printf 'refused\n'; return ;;
                200)
                    if serving=$(jq -r --arg head "$head" '.capabilities | .service == "boss-jobs-api" and .commit == $head' \
                        2>/dev/null <<< "${response%$'\n'*}") && [ "$serving" = true ]; then
                        date -u +%s
                        return
                    fi
                    ;;
            esac
        else
            case "$?" in 3 | 4 | 127) printf 'unknown\n'; return ;; esac
        fi
        if [ "$SECONDS" -eq "$tick" ]; then sleep 1; fi
    done
    printf 'unrecovered\n'
}

roll_window_count() {
    local before="$1" after="$2"
    if [ -z "$before" ] || [ -z "$after" ]; then
        printf 'unknown\n'
    else
        jq -nr --argjson before "$before" --argjson after "$after" '($after - $before) | length'
    fi
}

# A namespace's `app=boss` replicas can change in the manifest apply as
# well as the image patch. Compare UIDs so pruning history cannot hide a
# new ReplicaSet, and exclude anything controlled by another workload.
roll_window_snapshot() (
    local k="$1" ns="$2" list
    # shellcheck disable=SC2086 # $k is a command line, split on purpose
    list=$(timeout -k 1 5 $k get rs -n "$ns" -l app=boss -o json --request-timeout=4s) || return 1
    jq -ce '[.items | if type == "array" then .[] else error("invalid ReplicaSet list") end |
        select(any(.metadata.ownerReferences[]?;
            .kind == "Deployment" and .name == "boss" and .controller == true)) |
        .metadata.uid | if type == "string" and length > 0 then . else error("missing ReplicaSet UID") end]' \
        <<< "$list"
)

# Each instance already exposes the jobs Service on the forge's LAN.
# Read its own address and named port, never a fallback to the source.
roll_window_url() {
    local k="$1" ns="$2" service url rc=0
    # shellcheck disable=SC2086 # $k is a command line, split on purpose
    service=$(timeout -k 1 5 $k get svc boss-jobs-internal -n "$ns" -o json --request-timeout=4s) || rc=$?
    case "$rc" in 0) ;; 124 | 137) return 1 ;; *) return 2 ;; esac
    url=$(jq -r --arg ns "$ns" 'select(.metadata.namespace == $ns and .metadata.name == "boss-jobs-internal") |
        . as $svc | .status.loadBalancer.ingress[0].ip |
        strings | select(test("^[0-9.]+$")) | . as $ip |
        $svc.spec.ports[] | select(.name == "jobs") | .port | numbers |
        "http://\($ip):\(.)"' <<< "$service") || return 1
    [ -n "$url" ] || return 1
    printf '%s\n' "$url"
}

roll_window_baseline() {
    [ -n "${ROLL_WINDOW_DIR:-}" ] || return 0
    roll_window_snapshot "$1" "$2" > "$ROLL_WINDOW_DIR/$2.before" || true
}

roll_window_count_after() {
    local k="$1" ns="$2" after before
    [ -n "${ROLL_WINDOW_DIR:-}" ] && [ -s "$ROLL_WINDOW_DIR/$ns.before" ] || return 0
    read -r before < "$ROLL_WINDOW_DIR/$ns.before" || return 0
    if after=$(roll_window_snapshot "$k" "$ns"); then
        roll_window_count "$before" "$after" > "$ROLL_WINDOW_DIR/$ns.count" || true
    fi
}

# The observer owns only its result file and the journal. The parent
# alone writes the run summary. Nothing joins the observer on the
# rollout or rollback path (design 72aed985, independent review Q2).
roll_window_finish() {
    local ns="$1" prefix="$2" from to duration='unknown' count key at='unknown'
    ROLL_WINDOW_VALUES=()
    [ -n "${ROLL_WINDOW_DIR:-}" ] && [ -f "$ROLL_WINDOW_DIR/$ns.from" ] || return 0
    read -r from < "$ROLL_WINDOW_DIR/$ns.from" || return 0
    to=$(cat "$ROLL_WINDOW_DIR/$ns.to" 2>/dev/null) || to=unknown
    count=$(cat "$ROLL_WINDOW_DIR/$ns.count" 2>/dev/null) || count=unknown
    case "$to" in
        unrecovered | refused | unknown) at=$to ;;
        '' | *[!0-9]*) ;;
        *)
            if [ "$to" -ge "$from" ]; then
                at=$(date -u -d "@$to" +%Y-%m-%dT%H:%M:%SZ) || at=unknown
                [ "$at" = unknown ] || duration=$((to - from))
            fi
            ;;
    esac
    from=$(date -u -d "@$from" +%Y-%m-%dT%H:%M:%SZ) || return 0
    ROLL_WINDOW_VALUES=("roll_namespace=$ns" "dark_from=$from" "dark_to=$at" "dark_seconds=$duration" "rollouts=$count")
    printf 'cluster-deploy-runner: roll window %s\n' "${ROLL_WINDOW_VALUES[*]}"
    for key in "${ROLL_WINDOW_VALUES[@]}"; do
        run_summary_field "$prefix${key%%=*}" "${key#*=}"
    done
}

# roll_deployment K REGISTRY HEAD LAST_GOOD FAILED_FILE [NAMESPACE]
#   Patch deploy/boss to REGISTRY:HEAD and wait for Ready. If it never
#   goes Ready: quarantine HEAD in FAILED_FILE and roll back to the
#   NAMED target — REGISTRY:LAST_GOOD when a converged build is known,
#   else the image that was running before the patch — then wait for
#   that to be Ready. Returns 0 only when HEAD is serving.
#
#   NAMESPACE defaults to `boss`, the source instance. Every other
#   instance (infra/cluster/instances.toml; backlog 07d7549c) runs the
#   same deploy/boss in its own namespace and is rolled by this same
#   function — one definition of "roll, prove Ready, or roll back to a
#   named build", not one per instance. The runner hands each instance
#   its OWN quarantine file: a head that booted on prod and fails on the
#   playground is the playground's environment (its secrets, its
#   volumes), not a bricked build, and must not hold prod's next
#   converge.
roll_deployment() {
    local k="$1" registry="$2" head="$3" last_good="$4" failed_file="$5" ns="${6:-boss}"
    local pre_image window="${ROLL_WINDOW_DIR:-}" from url to url_rc=0 patch_rc=0 budget=420
    pre_image=$($k get deploy boss -n "$ns" -o jsonpath='{.spec.template.spec.containers[0].image}')
    outgoing_follow "$k" "$ns"
    if [ -n "$window" ]; then
        url=$(roll_window_url "$k" "$ns") || url_rc=$?
        if ! from=$(date -u +%s); then
            echo "cluster-deploy-runner: roll start time unavailable in $ns" >&2
        fi
    fi
    _patch_boss_image "$k" "$registry:$head" "$ns"
    patch_rc=$?
    if [ "$patch_rc" -eq 0 ] && [ -n "${from:-}" ]; then
        if printf '%s\n' "$from" > "$window/$ns.from"; then
            printf 'cluster-deploy-runner: roll window started namespace=%s from_epoch=%s\n' "$ns" "$from"
            case "$url_rc" in
                0)
                    (
                        to=$(roll_window_probe "$url" "${HEAD_FULL:-$head}" "$budget" "$window") || exit 0
                        printf 'cluster-deploy-runner: roll window namespace=%s from_epoch=%s recovery=%s\n' "$ns" "$from" "$to"
                        printf '%s\n' "$to" > "$window/$ns.tmp" && mv "$window/$ns.tmp" "$window/$ns.to"
                    ) &
                    ;;
                2) printf 'refused\n' > "$window/$ns.to" ;;
            esac
        fi
    fi
    if $k rollout status deploy/boss -n "$ns" --timeout="${budget}s"; then
        outgoing_last_words "$ns"
        return 0
    fi
    # `Recreate`: the outgoing pod is gone by now whether or not HEAD
    # came up, so what it said is complete — and a bricked head is
    # exactly when it is wanted.
    outgoing_last_words "$ns"
    echo "$head" > "$failed_file"
    local target
    if [ -n "$last_good" ] && [ "$last_good" != "none" ]; then
        target="$registry:$last_good"
    else
        target="$pre_image"
    fi
    echo "cluster-deploy-runner: $head never went Ready in $ns — rolling back to $target (the last converged build, by name)" >&2
    if _patch_boss_image "$k" "$target" "$ns" \
        && $k rollout status deploy/boss -n "$ns" --timeout=300s; then
        echo "cluster-deploy-runner: rolled back — cluster serves $target in $ns; $head is quarantined there (rm $failed_file to retry it)" >&2
    else
        echo "cluster-deploy-runner: ROLLBACK OF $ns TO $target ALSO FAILED — the instance needs hands NOW" >&2
    fi
    return 1
}

# THE OUTGOING POD'S LAST WORDS (backlog d44ac67f). A `Recreate` roll
# deletes the old pod and its log with it, and that log is the ONLY
# place a dying process can say why it could not state its end: the
# ERROR line `Evidence::end` writes (every attempt, how it ended, after
# how long), the SIGTERM watcher's "did not state its end within 10s",
# and the launcher's own "launcher SIGTERM" line, which says the signal
# arrived at all. It cannot write any of that to the log it is failing
# to reach, and the next process cannot know it. On 2026-10-22 the rolls
# at 16:31Z and 17:11Z stated 2 of 21 and 0 of 21 machine-gate ends,
# took 75 and 76 s against ~41 s for the eleven around them, and reset
# the clean window that gates the machine token's enforce (6805c764) —
# and the cause died with the pod, both times. This runner holds the
# admin credential, owes nothing to the pod it rolls and is already
# watching the roll, so it is the reader that outlives the pod.
#
# outgoing_follow K NAMESPACE
#   Before the patch, while the pod still exists: follow the Running
#   boss pod's log from now (`--since-time`, so only what it says while
#   it is rolled) into a file under the converge's state directory, in
#   the background, bounded by BOSS_OUTGOING_FOLLOW_S. Sets the
#   _OUTGOING_* globals outgoing_last_words reads — a background job's
#   pid can only be waited on by the shell that started it, so this
#   cannot answer through a command substitution. Never fails the roll.
outgoing_follow() {
    local k="$1" ns="$2" dir
    _OUTGOING_POD="" _OUTGOING_PID="" _OUTGOING_LOG="" _OUTGOING_WHY=""
    _OUTGOING_SINCE=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    _OUTGOING_POD=$($k get pods -n "$ns" -l app=boss --field-selector=status.phase=Running \
        -o jsonpath='{.items[0].metadata.name}' 2>/dev/null) || _OUTGOING_POD=""
    if [ -z "$_OUTGOING_POD" ]; then
        _OUTGOING_WHY="no Running boss pod in $ns before the patch — nothing was rolled out from under, or the read was refused"
        return 0
    fi
    dir="${BOSS_OUTGOING_DIR:-${CONVERGE_STATE:-/var/lib/boss/converge}/outgoing}"
    if ! mkdir -p "$dir" 2>/dev/null; then
        _OUTGOING_WHY="$dir could not be created, so $_OUTGOING_POD's log was not followed"
        _OUTGOING_POD=""
        return 0
    fi
    # Kept two weeks: long enough for the next reader of a dropped roll.
    find "$dir" -maxdepth 1 -name '*.log' -mtime +14 -delete 2>/dev/null || true
    _OUTGOING_LOG="$dir/$ns-$(date -u +%Y%m%dT%H%M%SZ)-$_OUTGOING_POD.log"
    outgoing_pulls_read "$k" "$ns"
    # shellcheck disable=SC2086 # $k is a command line (docker run … kubectl)
    timeout "${BOSS_OUTGOING_FOLLOW_S:-600}" $k logs -n "$ns" "pod/$_OUTGOING_POD" -c boss \
        -f --timestamps --since-time="$_OUTGOING_SINCE" </dev/null >"$_OUTGOING_LOG" 2>&1 &
    _OUTGOING_PID=$!
    # Let the stream attach before the patch starts the termination.
    sleep "${BOSS_OUTGOING_CONNECT_S:-2}"
}

# outgoing_pulls_read K NAMESPACE
#   HOW MANY STATION PULLS EXPIRED, over days (backlog 312c9917). Each pull
#   leaves one line in the pod's log, `station pull closed: <ending>
#   request_id=…`, and the log goes with the pod, about hourly. So the whole
#   log is read once here, before the patch, and only those lines and the
#   time of its first line are kept: that time is where the count starts,
#   because a log kubelet has turned over begins later than its pod did.
#   Bounded by BOSS_OUTGOING_READ_S. Never fails the roll.
outgoing_pulls_read() {
    local k="$1" ns="$2"
    _OUTGOING_PULLS="" _OUTGOING_PULLS_RC=0
    # shellcheck disable=SC2086 # $k is a command line (docker run … kubectl)
    _OUTGOING_PULLS=$(
        set -o pipefail
        timeout "${BOSS_OUTGOING_READ_S:-60}" $k logs -n "$ns" "pod/$_OUTGOING_POD" -c boss \
            --timestamps </dev/null 2>/dev/null \
            | awk 'NR == 1 { print "from " $1 } /station pull closed: / { print }'
    ) || _OUTGOING_PULLS_RC=$?
}

# outgoing_pulls_count FOLLOW_RC
#   The pulls of outgoing_pulls_read and of the follow, which overlap for a
#   moment and so are counted by request id, as one JSON object: `from`,
#   `total`, and `by_ending`. The count covers the pod to its end only if
#   BOTH were whole: the read, and a follow that kubectl ended with 0 after
#   the launcher's SIGTERM. Either one unread or cut says so and gives no
#   count: no evidence is not a count of zero, and part is not the whole.
outgoing_pulls_count() {
    { printf '%s\n' "${_OUTGOING_PULLS:-}"; cat -- "$_OUTGOING_LOG" 2>/dev/null || true; } \
        | jq -Rnc --argjson rc "${_OUTGOING_PULLS_RC:-1}" --argjson follow "${1:-1}" '
        [inputs | gsub("\u001b\\[[0-9;]*m"; "")] as $l
        | ($l[0] // "") as $head
        | if $rc != 0 or ($head | startswith("from ") | not)
          then {read: false, why: "the log read before the roll ended \($rc)"}
          elif $follow != 0
          then {read: false, why: "the follow of the roll ended \($follow)"}
          elif any($l[]; test("launcher SIGTERM")) | not
          then {read: false, why: "the follow of the roll ended before the pod was told to stop"}
          else [$l[] | capture("station pull closed: (?<end>[a-z-]+) request_id=(?<id>[0-9a-f-]+)")]
            | unique_by(.id)
            | {read: true, from: $head[5:], total: length,
               by_ending: (group_by(.end) | map({key: .[0].end, value: length}) | from_entries)}
          end' 2>/dev/null \
        || printf '%s' '{"read":false,"why":"the pull lines could not be counted"}'
}

# outgoing_last_words NAMESPACE
#   After the rollout returns (the old pod is gone under `Recreate`):
#   wait for the follower, keep its whole capture where it is, and
#   record `outgoing_pod_<NAMESPACE>` on the run summary — the pod, the
#   follower's exit, whether the launcher saw SIGTERM, the first and
#   last instants it said anything, and every `gate evidence` line (up
#   to 20, each up to 500 characters, colour codes stripped). The
#   journal gets the same lines. Never fails the roll.
outgoing_last_words() {
    local ns="$1" rc=0 said pulls
    if [ -z "${_OUTGOING_POD:-}" ]; then
        echo "cluster-deploy-runner: outgoing pod in $ns not followed: ${_OUTGOING_WHY:-unknown}" >&2
        command -v run_summary_json >/dev/null 2>&1 || return 0
        said=$(jq -nc --arg why "${_OUTGOING_WHY:-unknown}" '{followed: false, why: $why}' 2>/dev/null) || return 0
        run_summary_json "outgoing_pod_$ns" "$said"
        return 0
    fi
    wait "$_OUTGOING_PID" || rc=$?
    pulls=$(outgoing_pulls_count "$rc")
    said=$(jq -Rn --arg pod "$_OUTGOING_POD" --arg since "$_OUTGOING_SINCE" \
        --arg capture "$_OUTGOING_LOG" --argjson rc "$rc" --argjson pulls "$pulls" '
        [inputs | gsub("\u001b\\[[0-9;]*m"; "")] as $l
        | [$l[] | select(test("gate evidence"))] as $g
        | {followed: true, pod: $pod, since: $since, follow_rc: $rc,
           lines: ($l | length),
           sigterm_seen: any($l[]; test("launcher SIGTERM")),
           first_at: (($l[0] // "") | split(" ")[0]),
           last_at: (($l[-1] // "") | split(" ")[0]),
           gate_evidence_lines: ($g | length),
           gate_evidence: [$g[:20][] | .[0:500]],
           station_pulls: $pulls,
           capture: $capture}' <"$_OUTGOING_LOG" 2>/dev/null) || said=""
    if [ -z "$said" ]; then
        echo "cluster-deploy-runner: outgoing pod $_OUTGOING_POD in $ns: its capture at $_OUTGOING_LOG could not be read back (follow rc $rc)" >&2
        return 0
    fi
    echo "cluster-deploy-runner: outgoing pod $_OUTGOING_POD in $ns: $(jq -r '"follow rc \(.follow_rc), \(.lines) line(s), launcher SIGTERM seen: \(.sigterm_seen), \(.gate_evidence_lines) gate evidence line(s)"' <<<"$said"); capture kept at $_OUTGOING_LOG" >&2
    jq -r '.gate_evidence[] | "  " + .' <<<"$said" >&2 || true
    command -v run_summary_json >/dev/null 2>&1 || return 0
    run_summary_json "outgoing_pod_$ns" "$said"
    return 0
}

_patch_boss_image() {
    local k="$1" image="$2" ns="${3:-boss}"
    $k patch deploy boss -n "$ns" --type=json \
        -p "[{\"op\":\"replace\",\"path\":\"/spec/template/spec/containers/0/image\",\"value\":\"$image\"},{\"op\":\"replace\",\"path\":\"/spec/template/spec/initContainers/0/image\",\"value\":\"$image\"}]"
}

# AN INSTANCE WITHOUT ITS SECRETS IS SKIPPED, BY NAME (backlog 07d7549c;
# car cb784b3a held on the dock 2026-09-16). Every Secret an instance's
# manifests reference is minted out of tree, once per namespace, by
# David. As first built the runner applied the playground and then
# waited 420 s + 300 s on a rollout its pods could not start, and every
# train's converge ended "Maintenance failed" until that ceremony —
# a scheduled alarm, not reliability. So before a second instance is
# applied the runner asks whether the Secrets it needs exist, and an
# instance missing any is skipped whole: the names ride the converge
# packet, the shapes to mint are printed (names and keys, never values),
# and the converge exits 0 with prod applied, rolled, stamped and
# verified exactly as before.
#
# manifest_secrets K PATH
#   The Secret names the objects at PATH (a file or a directory, as the
#   kubectl K sees it) REQUIRE: every env secretKeyRef, every secret
#   volume and every imagePullSecret, minus those marked `optional:
#   true` — the pod boots without those. DERIVED from the manifests
#   through kubectl's own parser (client dry run) and jq, never listed
#   here: a list would be the §9a pair that drifts the day a manifest
#   gains a reference. One name per line, sorted, unique.
manifest_secrets() {
    local k="$1" path="$2"
    # -s slurps kubectl's document stream into one array, so `unique`
    # spans every object rather than each document on its own.
    $k create --dry-run=client -o json -f "$path" | jq -rs '
        [ .[] | .. | objects | (
            (select(has("secretKeyRef")) | .secretKeyRef | select(.optional != true) | .name),
            (select(has("secretName")) | select(.optional != true) | .secretName),
            (select(has("imagePullSecrets")) | .imagePullSecrets[]? | .name)
        ) ] | unique | .[]'
}

# manifest_secret_keys K PATH
#   name<TAB>key for every required secretKeyRef at PATH — what the
#   `--from-literal` shapes below are built from.
manifest_secret_keys() {
    local k="$1" path="$2"
    $k create --dry-run=client -o json -f "$path" | jq -rs '
        [ .[] | .. | objects | select(has("secretKeyRef")) | .secretKeyRef
          | select(.optional != true) | "\(.name)\t\(.key)" ] | unique | .[]'
}

# secret_presence K NS NAME — the ONE read of "does this Secret exist",
#   for every loop in this file (CLAUDE.md §9a: instance_secret_gate and
#   connector_status each carried their own copy until 51c98681 needed a
#   third). Prints exactly one of:
#     present            the credential read it
#     absent             the server said not found — the Secret, or the
#                        whole namespace on a first converge; both are
#                        "it is not there"
#     cannot: REASON     a read the credential could not make (Forbidden,
#                        a dead apiserver) — neither answer, and the
#                        caller must not treat it as one
#   A here-string, not a pipe, for the grep: under pipefail a multi-line
#   error piped into `grep -q` can lose the race to SIGPIPE and read as
#   "cannot" (the #361-era gate flake).
secret_presence() {
    local k="$1" ns="$2" name="$3" out
    if out=$($k get secret -n "$ns" "$name" 2>&1); then
        echo present
        return 0
    fi
    if grep -qi 'not found' <<< "$out"; then
        echo absent
        return 0
    fi
    echo "cannot: $(head -n 1 <<< "$out")"
}

# instance_secrets_absent K KM NS PATH — the QUIET half of the gate.
#   Prints the required Secrets (manifest_secrets of PATH) that NS lacks,
#   space-separated in that order, empty when none, and returns 0; 2
#   when a read the credential could not make (the reason on stderr).
#   No verdict, no shapes: the runner asks this BEFORE it provisions
#   (provision_instance_secrets below) and instance_secret_gate after,
#   so a Secret the converge is about to mint is never printed as one a
#   person must (backlog dc1bc724).
instance_secrets_absent() {
    local k="$1" km="$2" ns="$3" path="$4"
    local required name answer absent=""
    required=$(manifest_secrets "$km" "$path") || return 2
    for name in $required; do
        answer=$(secret_presence "$k" "$ns" "$name")
        case "$answer" in
            present) ;;
            absent) absent="$absent $name" ;;
            *)  echo "cluster-deploy-runner: cannot read Secret $ns/$name — ${answer#cannot: }" >&2
                return 2 ;;
        esac
    done
    echo "${absent# }"
}

# instance_secret_gate K KM NS PATH
#   0  every required Secret exists in NS — apply the instance
#   1  at least one is absent — SKIP the instance; stdout is the absent
#      names, space-separated (for the packet), and stderr carries the
#      `kubectl create secret` shape for each (names and keys only).
#      A namespace that does not exist yet answers NotFound for every
#      Secret, which is the truth on the first converge after landing.
#   2  a read the credential could not make — CANNOT TELL, which is
#      neither "present" nor "absent" (CLAUDE.md §Doors: a wrong target
#      answers instead of erroring; this one refuses instead).
#   K reads the cluster; KM is the kubectl that can see PATH (the
#   runner's manifests mount) — the same command when there is one.
instance_secret_gate() {
    local k="$1" km="$2" ns="$3" path="$4"
    local name absent keys
    absent=$(instance_secrets_absent "$k" "$km" "$ns" "$path") || return 2
    [ -n "$absent" ] || return 0
    echo "$absent"
    keys=$(manifest_secret_keys "$km" "$path")
    echo "cluster-deploy-runner: instance $ns SKIPPED — these Secrets are not minted in it: $absent" >&2
    echo "  Secrets never live in the tree (infra/cluster/manifests/README.md). Mint each once, in the" >&2
    echo "  namespace, with prod's copy as the shape; the instance applies on the next converge:" >&2
    for name in $absent; do
        local literals=""
        while IFS=$'\t' read -r n key; do
            [ "$n" = "$name" ] && literals="$literals --from-literal=$key=..."
        done <<< "$keys"
        if [ -n "$literals" ]; then
            echo "    kubectl -n $ns create secret generic $name$literals" >&2
        elif [ "$name" = forgejo-registry ] || grep -q 'registry' <<<"$name"; then
            echo "    kubectl -n $ns create secret docker-registry $name --docker-server=... --docker-username=... --docker-password=..." >&2
        else
            echo "    kubectl -n $ns create secret generic $name --from-file=<key>=<file>   # keys: kubectl -n boss get secret $name -o jsonpath='{.data}' | jq keys" >&2
        fi
    done
    return 1
}

# PROVISIONING MINTS AN INSTANCE'S OWN SECRETS (backlog dc1bc724; David
# 2026-09-16: no hand work unless absolutely required). The gate above
# was built with every Secret a person's to mint, and the playground
# was skipped on every converge from 2026-09-15 for want of that
# ceremony. Measured against its render (six names, five keys), the
# six are not one kind of thing, and only one of them is a person's:
#
#   internal  boss-secrets (postgres-password, admin-password, and
#             database-url composed from the password and the
#             instance's OWN postgres Service), boss-session-key —
#             random bytes NOBODY needs to know. Minted here, once,
#             when absent; the values ride kubectl's stdin, never its
#             argv and never this journal (names only).
#   shared    forgejo-registry (the registry pull credential), resend
#             (the mail sender) — the SAME credential as the source
#             instance's. Copied from the namespace instances.toml
#             names as `shares_with`: type and data, none of the
#             source object's identity. No `shares_with`: left absent,
#             named, and the gate names them to a person.
#   root      boss-oidc (client-secret) — the Kanidm OIDC client the
#             identity provider issues; the estate cannot mint it.
#             MEASURED in boss-gateway oidc.rs OidcConfig::from_env: an
#             EMPTY client secret is "no OIDC" and the gateway boots
#             with guest sessions and local auth; an ABSENT Secret
#             wedges the pod (the ref is not optional). So the object
#             is created with every key the manifests read present and
#             EMPTY — the way ensure_declared_secrets creates a broker
#             Secret — and the ceremony that registers the client fills
#             it. Until then the instance is guest-only, which is what
#             a public example needs.
#   by hand   everything else — today boss-tls, the lego certificate,
#             whose reference leaves with 974d2015 (everything behind
#             the tunnel). Not created; the gate still names it.
#
# The class is a decision per NAME and lives here beside its recipe,
# not on a roster: a roster line could not carry how a value is made,
# and a second copy of the class would be the §9a pair. The KEYS an
# internal Secret needs are still DERIVED from the manifests, and a key
# the recipe does not know refuses by name — a Secret minted without a
# key the pod reads is the same wedge one step later.

# instance_secret_class NAME — internal | shared | root | by-hand
instance_secret_class() {
    case "$1" in
        boss-secrets | boss-session-key) echo internal ;;
        forgejo-registry | resend) echo shared ;;
        boss-oidc) echo root ;;
        *) echo by-hand ;;
    esac
}

# _random_hex N — N random bytes as 2N hex characters, from the kernel.
#   coreutils only (od), so the forge host needs nothing new; hex is
#   URL-safe, which is what lets the password ride inside database-url
#   unescaped.
_random_hex() {
    od -An -tx1 -v -N "$1" /dev/urandom | tr -d ' \n'
}

# _postgres_endpoint KM PATH — service<TAB>port<TAB>user<TAB>db of the
#   postgres StatefulSet in the rendered manifests at PATH: the
#   StatefulSet's serviceName, and from the container carrying
#   POSTGRES_USER its first containerPort, POSTGRES_USER and
#   POSTGRES_DB. Empty when there is none.
_postgres_endpoint() {
    local km="$1" path="$2"
    $km create --dry-run=client -o json -f "$path" | jq -rs '
        [ .[] | select(.kind == "StatefulSet") | . as $s
          | .spec.template.spec.containers[]
          | select(any(.env[]?; .name == "POSTGRES_USER"))
          | [ $s.spec.serviceName,
              (.ports[0].containerPort | tostring),
              (.env[] | select(.name == "POSTGRES_USER") | .value),
              (.env[] | select(.name == "POSTGRES_DB") | .value) ]
          | @tsv ] | first // empty'
}

# _secret_json NS NAME TYPE KEYMAP — a Secret object as JSON. KEYMAP is
#   key<TAB>variable per line; each data[key] is that ENVIRONMENT
#   variable's value, base64 by jq. Values pass through the environment
#   and stdin only — `ps` shows neither — and this journal never
#   prints the object.
_secret_json() {
    local ns="$1" name="$2" type="$3" keymap="$4"
    KEYMAP="$keymap" jq -n --arg ns "$ns" --arg name "$name" --arg type "$type" '
        { apiVersion: "v1", kind: "Secret", type: $type,
          metadata: { name: $name, namespace: $ns },
          data: ( [ $ENV.KEYMAP | split("\n")[] | select(length > 0) | split("\t")
                    | { key: .[0], value: ($ENV[.[1]] | @base64) } ]
                  | from_entries ) }'
}

# _create_secret KI JSON — the ONE create: the object on stdin of the
#   kubectl that reads stdin (the runner's KAPPLY; a `docker run`
#   without -i reads nothing, which was the step-plugins bug). `create`,
#   not `apply`: an object that exists is AlreadyExists, never
#   rewritten. Prints nothing on success; on failure the first line of
#   kubectl's error — which names the object and the reason, never its
#   data — and returns 1.
_create_secret() {
    local ki="$1" json="$2" out
    if out=$(printf '%s' "$json" | $ki create -f - 2>&1); then
        return 0
    fi
    head -n 1 <<< "$out"
    return 1
}

# provision_instance_secrets K KI KM NS PATH SHARE_NS ABSENT
#   For each Secret in ABSENT (instance_secrets_absent's answer for NS
#   against the rendered manifests at PATH): mint, copy from SHARE_NS
#   (a namespace, or empty when the instance shares with nobody),
#   create empty, or leave alone — by instance_secret_class. K reads
#   the cluster (the source's copy of a shared Secret), KI creates from
#   stdin, KM sees PATH. Prints ONE line for the converge packet:
#     minted a, b | copied c, d from SRC | empty e (…) | cannot f (REASON), … | by hand g, …
#   (each part only when non-empty; `nothing absent` for an empty
#   ABSENT). Returns 0 in every case: the line is the verdict, the gate
#   that follows decides whether the instance applies, and a Secret the
#   converge could not make is named there too. The runner's journal
#   carries this line and nothing else about these Secrets.
provision_instance_secrets() {
    local k="$1" ki="$2" km="$3" ns="$4" path="$5" share_ns="$6" absent="$7"
    local name keys keys_unread class required key bad json err endpoint keymap
    local svc port user db pw
    local minted="" copied="" empty="" cannot="" byhand=""
    if [ -z "$absent" ]; then
        echo "nothing absent"
        return 0
    fi
    # A FAILED KEY READ IS NOT "NO KEYS" (backlog f280dd01 item 3). It
    # used to leave `required` empty, so boss-secrets passed its key
    # check with nothing to check and a root Secret was created with no
    # keys at all — a create acting on an input it never read. The two
    # that consult the keys are named `cannot` instead and the next
    # converge tries again; the rest never read them.
    keys_unread=""
    keys=$(manifest_secret_keys "$km" "$path") || keys_unread=1
    for name in $absent; do
        class=$(instance_secret_class "$name")
        if [ -n "$keys_unread" ] && { [ "$name" = boss-secrets ] || [ "$class" = root ]; }; then
            cannot="${cannot:+$cannot, }$name (the rendered manifests' secret keys could not be read, so the keys it must carry are unknown)"
            continue
        fi
        required=$(awk -F'\t' -v n="$name" '$1 == n { print $2 }' <<< "$keys")
        case "$class" in
            internal)
                case "$name" in
                    boss-secrets)
                        # Every key the manifests read must be one the
                        # recipe makes; a recipe is not a guess.
                        bad=""
                        for key in $required; do
                            case "$key" in
                                postgres-password | admin-password | database-url) ;;
                                *) bad="$key" ;;
                            esac
                        done
                        if [ -n "$bad" ]; then
                            cannot="${cannot:+$cannot, }$name (the manifests read key $bad, which the converge has no recipe for)"
                            continue
                        fi
                        endpoint=$(_postgres_endpoint "$km" "$path")
                        if [ -z "$endpoint" ]; then
                            cannot="${cannot:+$cannot, }$name (no postgres StatefulSet in the rendered manifests to compose database-url from)"
                            continue
                        fi
                        IFS=$'\t' read -r svc port user db <<< "$endpoint"
                        pw=$(_random_hex 24)
                        # The URL the boss pod and every chore read
                        # (boss.yaml: DATABASE_URL / BOSS_POSTGRES_URL),
                        # pointing INTO this instance by its own
                        # Service's cluster DNS name — the name
                        # render-instance.sh substitutes per namespace.
                        json=$(V_PG="$pw" V_ADMIN="$(_random_hex 24)" \
                            V_URL="postgres://$user:$pw@$svc.$ns.svc.cluster.local:$port/$db" \
                            _secret_json "$ns" "$name" Opaque \
                            $'postgres-password\tV_PG\nadmin-password\tV_ADMIN\ndatabase-url\tV_URL') ;;
                    boss-session-key)
                        # boss.yaml projects key `session.key` to the
                        # path BOSS_SESSION_KEY names; boss-gateway
                        # load_or_create_session_key reads it as hex and
                        # wants at least 32 bytes decoded — 32 random
                        # bytes as 64 hex characters, the prod shape.
                        json=$(V_KEY="$(_random_hex 32)" \
                            _secret_json "$ns" "$name" Opaque $'session.key\tV_KEY') ;;
                esac
                if err=$(_create_secret "$ki" "$json"); then
                    minted="${minted:+$minted, }$name"
                else
                    cannot="${cannot:+$cannot, }$name ($err)"
                fi ;;
            shared)
                if [ -z "$share_ns" ]; then
                    cannot="${cannot:+$cannot, }$name (shared, but [$ns] declares no shares_with in instances.toml)"
                    continue
                fi
                # The object, not its presence (secret_presence is the
                # one presence read): type and data survive, the
                # source's identity — uid, resourceVersion, timestamps,
                # managedFields, the last-applied annotation — does not.
                if ! json=$($k get secret "$name" -n "$share_ns" -o json 2>&1); then
                    if grep -qi 'not found' <<< "$json"; then
                        cannot="${cannot:+$cannot, }$name (not found in $share_ns)"
                    else
                        cannot="${cannot:+$cannot, }$name ($(head -n 1 <<< "$json"))"
                    fi
                    continue
                fi
                json=$(jq --arg ns "$ns" '
                    { apiVersion, kind, type, data,
                      metadata: ({ name: .metadata.name, namespace: $ns }
                                 + (if .metadata.labels then { labels: .metadata.labels } else {} end)) }' <<< "$json")
                if err=$(_create_secret "$ki" "$json"); then
                    copied="${copied:+$copied, }$name"
                else
                    cannot="${cannot:+$cannot, }$name ($err)"
                fi ;;
            root)
                # Every key the manifests read, present and empty.
                keymap=""
                for key in $required; do
                    keymap="$keymap$key"$'\t'"V_EMPTY"$'\n'
                done
                json=$(V_EMPTY="" _secret_json "$ns" "$name" Opaque "$keymap")
                if err=$(_create_secret "$ki" "$json"); then
                    empty="${empty:+$empty, }$name"
                else
                    cannot="${cannot:+$cannot, }$name ($err)"
                fi ;;
            *)  byhand="${byhand:+$byhand, }$name" ;;
        esac
    done
    local line=""
    [ -z "$minted" ] || line="minted $minted"
    [ -z "$copied" ] || line="${line:+$line | }copied $copied from $share_ns"
    [ -z "$empty" ] || line="${line:+$line | }empty $empty (guest sessions only until a Kanidm client exists — root ceremony)"
    [ -z "$cannot" ] || line="${line:+$line | }cannot $cannot"
    [ -z "$byhand" ] || line="${line:+$line | }by hand $byhand"
    echo "$line"
    return 0
}

# THE TUNNEL CONNECTOR REPORTS AFTER THE ROLL (backlog 5a2bb0ce; design
# 4c565f8c, David 2026-09-16). Every public hostname reaches the cluster
# through a Cloudflare Tunnel whose connector is a declared prod
# workload (infra/cluster/manifests/cloudflared.yaml). Its credentials
# are one Secret minted once by David; the connector is applied with
# prod's manifests whether or not that Secret exists, and prod's apply
# has no secret gate (the gate above is for a SECOND instance). So the
# converge reads the connector's state after the roll and puts it on
# the packet, where the car's probe reads it — never in the journal
# alone (CLAUDE.md §Diagnosis: a check nobody reads is not running).
#
# connector_status K KM NS PATH DEPLOY
#   Print exactly one line — the connector's state as this converge read
#   it — and return 0 in every case: the tunnel is not what a train
#   delivers, and a converge that failed on a Cloudflare-side fault
#   would hold every train's packet red for something no train can fix.
#     connected                        the rollout completed: every replica
#                                      Ready, and readiness IS cloudflared's
#                                      own /ready, 200 only with a live
#                                      edge connection
#     not-ready                        the rollout did not complete in time
#                                      — the Secret exists; read the pods
#     skipped (secret absent: NAMES)   a Secret the manifest at PATH requires
#                                      is not minted in NS; the pods cannot
#                                      start, and no rollout is waited on
#     unknown (REASON)                 a read the credential could not make
#   The Secret names are DERIVED from the rendered manifest at PATH
#   through manifest_secrets, exactly as instance_secret_gate derives
#   an instance's — never listed here (§9a). K reads the cluster; KM is
#   the kubectl that can see PATH (the runner's manifests mount).
connector_status() {
    local k="$1" km="$2" ns="$3" path="$4" deploy="$5"
    local required name answer absent=""
    if ! required=$(manifest_secrets "$km" "$path"); then
        echo "unknown (cannot derive the Secrets from $path)"
        return 0
    fi
    for name in $required; do
        answer=$(secret_presence "$k" "$ns" "$name")
        case "$answer" in
            present) ;;
            absent) absent="$absent $name" ;;
            *)  echo "unknown (cannot read Secret $ns/$name: ${answer#cannot: })"
                return 0 ;;
        esac
    done
    if [ -n "$absent" ]; then
        echo "skipped (secret absent:$absent)"
        return 0
    fi
    if $k rollout status "deploy/$deploy" -n "$ns" --timeout=120s >/dev/null 2>&1; then
        echo connected
    else
        echo not-ready
    fi
}

# skipped_entry NS ABSENT — the ONE spelling of a skipped instance on
#   the packet: `<ns> (secrets absent: a, b)`. Two loops build the
#   `instances_skipped` string (the runner's apply loop, and
#   instances_skipped_by_gate below for the tick that applies nothing)
#   and three readers parse it (infra/cluster/instances-skipped.lib.sh);
#   the entry is spelled here so the two writers cannot drift
#   (CLAUDE.md §9a).
skipped_entry() {
    printf '%s (secrets absent: %s)' "$1" "${2// /, }"
}
# skipped_tenant_entry NS WHY REPO REF — the same spelling for an
#   instance skipped over its TENANT SOURCE (backlog f4f5c387): WHY is
#   `unreadable` (the deploying tick measured that it cannot read
#   REPO@REF) or `not delivered` (the no-op tick found no
#   boss-tenant ConfigMap in NS — the instance was never applied). The
#   parser reads the reason as `tenant source unreadable` / `tenant not
#   delivered`; the repo and ref are the detail.
skipped_tenant_entry() {
    case "$2" in
        unreadable) printf '%s (tenant source unreadable: %s@%s)' "$1" "$3" "$4" ;;
        *)          printf '%s (tenant not delivered: %s@%s)' "$1" "$3" "$4" ;;
    esac
}

# THE TENANT SOURCE PER INSTANCE (backlog f4f5c387, car 2 of fcc1d57b;
# David 2026-09-16 'Let's do it'). An instance's tenant is either a
# directory the image ships or a repository on the forge that this
# converge checks out beside the product and delivers as the
# `boss-tenant` ConfigMap — infra/cluster/instances.toml says which,
# and render-instance.sh --instances carries the repo and ref as its
# seventh and eighth columns (and the instance's optional site as the
# ninth). The functions below are the repo half, written so a fixture
# forge can exercise every verdict.
#
# THE CONVERGE READS A TENANT WITH NO CREDENTIAL (backlog 683d7fe9, car
# 2). It read it over HTTP as the checkout's owner, with his forge token
# behind a credential helper in his global git config; it runs as root
# now, and root holds neither — and needs neither, because the tenant is
# a repository of the forge on this very host. So it is read the way
# root's own tree is (root-tree.sh): from the forge's repository on
# disk, at the path forge-repo-path.sh derives from the compose file that
# declares it (owner/name.git under the forge's repository root), with
# the SERVING side run as that repository's owner (`--upload-pack
# '<runas> git upload-pack'`) — so root's git never opens a repository
# another account owns, neither that repository's config nor its hooks
# are in play, and what root parses is a pack, checked
# (fetch.fsckObjects). The settings that make that safe are root-tree.sh's
# and are held equal to it by root_tree_sh.rs (CLAUDE.md §9a: like the
# probe view's fetch, this one cannot source root-tree.sh, which is a
# verb and not a library).
#
# tenant_repo_url, _tenant_url_from_remote and redact_url below are not
# the converge's any more: merge-tenant-main.sh, which PUSHES to a tenant
# and so needs a credential, derives its URL with them.

# tenant_repo_path TENANT_REPO — where TENANT_REPO's bare repository is
#   on this host, printed; rc 2 (nothing printed) when TENANT_REPO is not
#   an owner/name. Whether it is THERE is the read's question, not this.
tenant_repo_path() {
    [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || return 2
    (
        unset BOSS_FORGE_REPO_PATH
        BOSS_FORGE_REPO_SLUG="$1"
        # shellcheck source=infra/forge/forge-repo-path.sh
        . "$(dirname "${BASH_SOURCE[0]}")/forge-repo-path.sh"
        printf '%s\n' "$FORGE_REPO"
    )
}
# tenant_repo_runas PATH — the words that run a command as PATH's owner,
#   root-tree.sh's source_runas rule: empty when this process IS the
#   owner, `runuser -u <name> --` when the uid has a name, `setpriv` by
#   number when it does not (a container's uid with no host account).
#   rc 1 when the owner cannot be read.
tenant_repo_runas() {
    local uid gid name nameless=""
    uid="$(stat -c %u -- "$1" 2>/dev/null)" || return 1
    gid="$(stat -c %g -- "$1" 2>/dev/null)" || return 1
    [[ "$uid" =~ ^[0-9]+$ && "$gid" =~ ^[0-9]+$ ]] || return 1
    if [ "$uid" = "$(id -u)" ]; then
        printf ''
        return 0
    fi
    # A uid with no passwd entry is the setpriv case, by number; the
    # failed lookup is said as that, never taken for an empty name.
    name="$(getent passwd "$uid" 2>/dev/null | cut -d: -f1)" || nameless=1
    if [ -z "$nameless" ] && [[ "$name" =~ ^[a-z_][a-z0-9_-]*$ ]]; then
        printf 'runuser -u %s --' "$name"
    else
        printf 'setpriv --reuid=%s --regid=%s --clear-groups --' "$uid" "$gid"
    fi
}
# _tenant_source TENANT_REPO REF — sets TENANT_PATH and TENANT_RUNAS for
#   a read; rc 2 when no path can be derived, 1 (the reason on stderr)
#   when there is no repository there or its owner cannot be read.
_tenant_source() {
    TENANT_PATH="" TENANT_RUNAS=""
    TENANT_PATH=$(tenant_repo_path "$1") || return 2
    if [ ! -d "$TENANT_PATH" ]; then
        printf 'tenant %s@%s is not readable: there is no repository at %s on this host\n' "$1" "$2" "$TENANT_PATH" >&2
        return 1
    fi
    if ! TENANT_RUNAS=$(tenant_repo_runas "$TENANT_PATH"); then
        printf 'tenant %s@%s is not readable: who owns %s cannot be read\n' "$1" "$2" "$TENANT_PATH" >&2
        return 1
    fi
}

# _tenant_url_from_remote URL TENANT_REPO — pure string work: the
#   remote's URL with its trailing owner/name[.git] replaced by
#   TENANT_REPO.git. Handles scheme://…/owner/name and host:owner/name.
_tenant_url_from_remote() {
    printf '%s\n' "$1" | sed -E "s#[^/:]+/[^/]+(\.git)?/?\$#$2.git#"
}
# tenant_repo_url REPO TENANT_REPO — the URL for TENANT_REPO, derived
#   from REPO's forgejo remote. On failure stdout is empty and stderr
#   names the reason. Returns 2 for a missing remote and 1 for an unreadable
#   or empty URL. Git's output may carry credentials, so report its status
#   without copying stderr (backlog 13a886fc).
tenant_repo_url() {
    local url rc=0
    url=$(git -C "$1" remote get-url forgejo 2>/dev/null) || rc=$?
    case "$rc" in
        0) ;;
        2)
            printf 'tenant_repo_url: checkout has no forgejo remote\n' >&2
            return 2
            ;;
        *)
            printf 'tenant_repo_url: git could not read the forgejo remote (exit %s)\n' "$rc" >&2
            return 1
            ;;
    esac
    if [ -z "$url" ]; then
        printf 'tenant_repo_url: the forgejo remote has an empty URL\n' >&2
        return 1
    fi
    _tenant_url_from_remote "$url" "$2"
}
# redact_url — a filter: the userinfo of every URL on stdin replaced by
#   <redacted>. Every git message about a tenant a writer pushes to goes
#   through it.
redact_url() {
    sed -E 's#://[^/@[:space:]]+@#://<redacted>@#g'
}
# tenant_source_check TENANT_REPO REF — MEASURES readability: `git
#   ls-remote` for REF (a branch or a tag) against the forge's own
#   repository, served as its owner. Prints the sha REF resolves to and
#   returns 0; returns 1 when there is no such repository or ref (the
#   reason on stderr); 2 when TENANT_REPO is not an owner/name.
#   GIT_TERMINAL_PROMPT=0 and a bound: a unit has no terminal, and a read
#   that hangs must end.
tenant_source_check() {
    local tenant="$1" ref="$2" out rc=0
    _tenant_source "$tenant" "$ref" || return $?
    out=$(timeout -k 5 "${BOSS_TENANT_READ_TIMEOUT:-120}" env GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0 \
        git -c core.hooksPath=/dev/null ls-remote --exit-code \
        --upload-pack="${TENANT_RUNAS:+$TENANT_RUNAS }git upload-pack" -- "file://$TENANT_PATH" \
        "refs/heads/$ref" "refs/tags/$ref" 2>&1) || rc=$?
    if [ "$rc" -ne 0 ]; then
        printf 'tenant %s@%s is not readable from %s (rc %s): %s\n' "$tenant" "$ref" "$TENANT_PATH" "$rc" "$out" >&2
        return 1
    fi
    # A here-string, not a pipe: `head` exits at its first line and a
    # producer still writing is SIGPIPE under pipefail.
    head -n1 <<< "$out" | cut -f1
}
# tenant_checkout TENANT_REPO REF DIR — a fresh shallow clone of REF into
#   DIR, replacing whatever DIR held: a stale checkout answering for a
#   moved ref is the wrong-target class. `file://`, because a plain path
#   makes git clone by copying the repository's files itself — the very
#   read of another account's repository the served pack exists to
#   avoid. rc 1 with the reason when the clone fails; 2 when TENANT_REPO
#   is not an owner/name.
tenant_checkout() {
    local out rc=0
    _tenant_source "$1" "$2" || rc=$?
    case "$rc" in
        0) ;;
        2) return 2 ;;
        # Nothing to clone from: what DIR held answers for nothing now.
        *) rm -rf "$3"; return "$rc" ;;
    esac
    rm -rf "$3"
    out=$(timeout -k 5 "${BOSS_TENANT_READ_TIMEOUT:-120}" env GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0 \
        git -c core.hooksPath=/dev/null -c fetch.fsckObjects=true clone -q --depth 1 --branch "$2" \
        --upload-pack="${TENANT_RUNAS:+$TENANT_RUNAS }git upload-pack" -- "file://$TENANT_PATH" "$3" 2>&1) || rc=$?
    if [ "$rc" -ne 0 ]; then
        printf 'tenant %s@%s could not be checked out from %s (rc %s): %s\n' "$1" "$2" "$TENANT_PATH" "$rc" "$out" >&2
        rm -rf "$3"
        return 1
    fi
}
# tenant_stage SRC STAGE — the tenant directory SRC flattened into STAGE
#   as ONE ConfigMap's keys: every file directly under SRC/seeds, and
#   SRC/tenant.toml as `tenant.toml` over any seeds/ copy (the root is
#   the canonical spelling; docs/tenant-contract.md). Flat because a
#   ConfigMap is flat and a mount inside a read-only mount cannot be
#   created — so the pod mounts this at /opt/boss/tenant/seeds and reads
#   BOSS_TENANT_DIR=/opt/boss/tenant, the seeds/tenant.toml spelling.
#   Prose and subdirectories (a README, an engine's data/) are not
#   seeds and are not staged. Refuses (rc 2, nothing staged) a
#   directory with no manifest, and one a ConfigMap cannot hold (the
#   API's 1 MiB object cap; the brewery's 500 KB seeds would fit, its
#   data/ would not — which is why it stays image-sourced).
tenant_stage() {
    local src="$1" stage="$2" f size
    if ! [ -f "$src/tenant.toml" ] && ! [ -f "$src/seeds/tenant.toml" ]; then
        echo "tenant_stage: $src holds no tenant.toml or seeds/tenant.toml — not a tenant directory" >&2
        return 2
    fi
    mkdir -p "$stage"
    if [ -d "$src/seeds" ]; then
        for f in "$src"/seeds/*; do
            [ -f "$f" ] && cp "$f" "$stage/"
        done
    fi
    if [ -f "$src/tenant.toml" ]; then
        cp "$src/tenant.toml" "$stage/tenant.toml"
    fi
    size=$(du -sb "$stage" | cut -f1)
    if [ "$size" -gt 1000000 ]; then
        echo "tenant_stage: $src stages $size bytes — over the 1 MiB a ConfigMap holds; a tenant this size is image-sourced (tenant_dir), not delivered" >&2
        rm -rf "$stage"
        return 2
    fi
    return 0
}
# THE CHECK BEFORE THE APPLY (backlog 1af5119d, 2026-09-19). The
# boss-tenant ConfigMap is what the gateway boots from, and the
# Deployment is strategy Recreate with the gateway and the jobs API in
# ONE container (infra/cluster/manifests/boss.yaml) — so a manifest
# the gateway refuses (car 32bec388's unparseable-manifest refusal, an
# unknown public_reads path, the launcher's 'not a tenant directory')
# takes the system of record down until the delivered file is fixed,
# and the watchdog rolls back IMAGES, not ConfigMaps. The 2026-09-07
# class one layer out: a boot guard that refuses to start takes the
# SoR down. So the converge judges the checkout with the product's
# own loaders — `boss tenant check`, the tree's CLI that install.sh
# takes out of the image on every tick (backlog 9f00a805) — BEFORE the
# ConfigMap is applied, and a refusal keeps the previous ConfigMap:
# the software converges, the tenant does not, and the packet says
# which file and line.
#
# tenant_check SRC [REPORT] — MEASURES that the checkout SRC can boot.
#   Runs `boss tenant check SRC` on the CHECKOUT (the contract's shape
#   — tenant.toml + seeds/; the flat stage would read every seed as
#   MISSING), which judges exactly the files the stage carries plus
#   root files that never stage and cannot fail it (UNKNOWN). Three
#   verdicts, never two:
#     rc 0  every file passed; nothing printed.
#     rc 1  REFUSED — prints `<path>:<line>` for the first MISSING or
#           INVALID row (`<path>` alone when the loader named no
#           line), the verb's whole report on stderr for the journal
#           and in REPORT when one is named (the packet carries it).
#     rc 3  COULD NOT CHECK — the CLI is not on this host, or it died
#           without a verdict (any exit but 0 and 1, or a 1 with no
#           refused row). Named on stderr. A caller treats it as a
#           refusal for the apply and says 'could not check', never
#           'checked': no evidence is not a pass.
#   BOSS_CLI names the binary (a test's stub); the default is `boss`
#   on PATH, /usr/local/bin/boss on the forge.
tenant_check() {
    local src="$1" report="${2:-}" cli="${BOSS_CLI:-boss}" out rc=0 row path
    [ -z "$report" ] || rm -f "$report"
    if ! command -v "$cli" >/dev/null 2>&1; then
        echo "tenant_check: $cli is not on this host — the tenant was NOT checked (install.sh installs the tree's CLI from the image on each forge converge)" >&2
        return 3
    fi
    out=$("$cli" tenant check "$src" 2>&1) || rc=$?
    case "$rc" in
        0) return 0 ;;
        1) ;;
        *)
            printf 'tenant_check: %s tenant check exited %s without a verdict — the tenant was NOT checked:\n%s\n' "$cli" "$rc" "$out" >&2
            return 3 ;;
    esac
    printf '%s\n' "$out" >&2
    [ -z "$report" ] || printf '%s\n' "$out" > "$report"
    # The first refused row of the verb's render (tenant.rs
    # Report::render: status, path, detail). A here-string, not a
    # pipe: awk stops at its first match, and a producer still
    # writing is SIGPIPE under pipefail.
    row=$(awk '$1 == "INVALID" || $1 == "MISSING" { print; exit }' <<< "$out")
    if [ -z "$row" ]; then
        printf 'tenant_check: %s tenant check exited 1 but named no MISSING or INVALID file — the tenant was NOT checked:\n%s\n' "$cli" "$out" >&2
        return 3
    fi
    path=$(awk '{ print $2 }' <<< "$row")
    if [[ "$row" =~ [[:space:]]line[[:space:]]+([0-9]+) ]]; then
        printf '%s:%s\n' "$path" "${BASH_REMATCH[1]}"
    else
        printf '%s\n' "$path"
    fi
    return 1
}
# replay_kept_alerts — file what this converge's alert door KEPT while
#   the record would not take it (backlog a604a35b). The watchdog used to
#   replay it: both units named one spool. The watchdog runs as root now
#   and presents the machine token, so it replays only a spool nobody but
#   root can write — never a file this account wrote — and the converge
#   files its own, on every tick, here. Same subshell and the same actor
#   as tenant_check_alert, for the same reasons; nothing kept is the
#   ordinary case and costs one directory read. It cannot fail a tick.
replay_kept_alerts() {
    local CDL_ALERT_MT_HDR=""
    if declare -F machine_token_header >/dev/null; then
        machine_token_header CDL_ALERT_MT_HDR "${JOBS_API:-${BOSS_JOBS_URL:-}}" || CDL_ALERT_MT_HDR=""
    fi
    (
        ALERT_ACTOR="automation:cluster-deploy-runner"
        . "$(dirname "${BASH_SOURCE[0]}")/alert-lib.sh"
        alert_replay
    ) || echo "cluster-deploy-runner: kept alerts were not all filed ($?) — they stay kept for the next tick" >&2
    return 0
}

# record_alert_spool — how many alerts this converge's spool holds, kept
#   and refused, on its packet as `alert_spool` (alert-lib.sh
#   alert_spool_counts says what each number means; backlog 9ca42fe5).
#   Called from the exit trap, so every run that ends says it, after the
#   replay and after any alert the run itself kept. In a subshell for the
#   same reason as tenant_check_alert: the door's own refusals exit. A
#   count that did not happen is said as `unread`, never left out and
#   never 0, and it cannot change how the converge ends.
record_alert_spool() {
    local counts uncounted=""
    counts=$(. "$(dirname "${BASH_SOURCE[0]}")/alert-lib.sh" && alert_spool_counts) || uncounted=1
    [ -z "$uncounted" ] && [ -n "$counts" ] || counts='{"unread":"the alert library did not answer, so nothing was counted; this run'"'"'s journal says why"}'
    run_summary_json alert_spool "$counts"
    return 0
}

# tenant_check_alert TITLE DETAIL — the refusal as a PACKET for the
#   platform owner, through the door the watchdog files with
#   (alert-lib.sh: filed when the API answers, KEPT in the spool and
#   filed by the next run that reaches it when it does not). In a
#   subshell so the door's own refusals (no JOBS_API in the
#   environment — sor.sh exits) cannot end the converge: visibility is
#   never a precondition. Signed as this runner, not as the watchdog.
tenant_check_alert() {
    # The alert door stamps the machine token (alert-lib.sh
    # alert_machine_headers), and it is sourced in the subshell below,
    # where the reader refuses a FIRST call. So the header directory is
    # opened here, in the converge's own shell; the door then only
    # writes its files into it. Never required: with no reader, no slot
    # or a refusal the alert is raised unstamped, as before (backlog
    # 2710c8fc).
    local CDL_ALERT_MT_HDR=""
    if declare -F machine_token_header >/dev/null; then
        machine_token_header CDL_ALERT_MT_HDR "${JOBS_API:-${BOSS_JOBS_URL:-}}" || CDL_ALERT_MT_HDR=""
    fi
    (
        ALERT_ACTOR="automation:cluster-deploy-runner"
        . "$(dirname "${BASH_SOURCE[0]}")/alert-lib.sh"
        alert "$1" "$2"
    ) || echo "cluster-deploy-runner: the alert door refused ($?) — the refusal is on this converge's packet and in this journal only" >&2
    return 0
}
# site_stage SRC STAGE — the tenant checkout's site/ directory flattened
#   into STAGE as ONE ConfigMap's keys (design b64c4377; backlog
#   c8f6b233): every file directly under SRC/site — the company website
#   the gateway serves under the instance's `site` hostname
#   (boss-gateway site.rs), delivered as the `boss-site` ConfigMap
#   beside boss-tenant, with the same shape and the same 1 MiB bound.
#   Prints the number of files staged. A checkout with NO site/ stages
#   nothing and prints 0 with rc 0 — an empty STAGE, from which the
#   runner applies an EMPTY ConfigMap: the tenant has no site yet, the
#   instance still converges, and the site hostname answers 404 until
#   the directory lands (the packet's `site_source` line says so). Not
#   a refusal, because a declared site whose content is one tenant
#   commit away must not hold the instance's converge. Over the bound
#   is rc 2, nothing staged, like tenant_stage.
site_stage() {
    local src="$1" stage="$2" f n=0 size
    rm -rf "$stage"
    mkdir -p "$stage"
    if [ -d "$src/site" ]; then
        for f in "$src"/site/*; do
            [ -f "$f" ] || continue
            cp "$f" "$stage/"
            n=$((n + 1))
        done
    fi
    size=$(du -sb "$stage" | cut -f1)
    if [ "$size" -gt 1000000 ]; then
        echo "site_stage: $src/site stages $size bytes — over the 1 MiB a ConfigMap holds; the site stays small by construction until it has a build of its own" >&2
        rm -rf "$stage"
        return 2
    fi
    printf '%s\n' "$n"
}

# instances_skipped_by_gate K KM SOURCE_NS INSTANCES MOUNT
#   The packet's `instances_skipped` string as the secret gate would
#   decide it NOW: instance_secret_gate asked for every instance but
#   the source, WRITING NOTHING — the reads the apply loop makes,
#   without the apply. INSTANCES is render-instance.sh --instances
#   (name<TAB>namespace<TAB>…); MOUNT is the rendered directory as KM
#   sees it. Prints the string (empty when nothing is skipped) and
#   returns 0; returns 2 when a read could not be made — the string is
#   then not knowable, and the caller must not guess one.
#   A repo-sourced instance (seventh column) with NO boss-tenant
#   ConfigMap in its namespace is skipped too (backlog f4f5c387): the
#   deploying tick delivers the ConfigMap before it applies, so its
#   absence means the instance was never applied — skipped over an
#   unreadable tenant, or not yet converged — and its hostname must
#   stay served by the source (the 40d46042 shape). The tick does not
#   re-measure readability: that is the deploying tick's finding, and
#   the cluster's state is what this read-only tick may ask.
# THE COLUMNS OF `render-instance.sh --instances` ARE TAB-SEPARATED AND
# MAY BE EMPTY. `IFS=$'\t' read` cannot read them: a tab is whitespace
# to `read`, and a run of whitespace delimiters collapses into one, so
# an empty column DISAPPEARS and every column after it shifts left.
# Measured 2026-09-16 23:34Z on the first converge after the prod flip
# (c7be253): prod's empty `shares_with` column shifted `tenant_repo`
# into `tenant_ref`, the runner asked the forge for repository `main`
# and answered `tenant_source: boss: unreadable (main@)` — nothing
# rolled, prod stayed on its old database while the Secret already
# named the new one. Every reader of the list goes through this: the
# tabs become a non-whitespace separator (ASCII 31, unit separator),
# which `read` keeps even when empty.
instance_rows() { # INSTANCES-TEXT — one row per line, columns joined by \037
    printf '%s\n' "$1" | tr '\t' '\037'
}
IFS_ROW=$'\037'

instances_skipped_by_gate() {
    local k="$1" km="$2" source_ns="$3" instances="$4" mount="$5"
    local iname ins_ns _t _s _h _share trepo tref absent err rc skipped=""
    while IFS="$IFS_ROW" read -r iname ins_ns _t _s _h _share trepo tref _site; do
        [ -n "$ins_ns" ] || continue
        [ "$ins_ns" = "$source_ns" ] && continue
        if [ -n "$trepo" ]; then
            rc=0
            err=$($k get configmap boss-tenant -n "$ins_ns" 2>&1 >/dev/null) || rc=$?
            if [ "$rc" -ne 0 ]; then
                # NotFound is the answer; anything else (Forbidden, a dark
                # API) is a read that was not made — CANNOT TELL, as the
                # secret gate treats it.
                case "$err" in
                    *NotFound*|*"not found"*) ;;
                    *) echo "instances_skipped_by_gate: cannot read ConfigMap boss-tenant in $ins_ns: $err" >&2; return 2 ;;
                esac
                skipped="${skipped:+$skipped; }$(skipped_tenant_entry "$ins_ns" "not delivered" "$trepo" "$tref")"
                continue
            fi
        fi
        rc=0
        absent=$(instance_secret_gate "$k" "$km" "$ins_ns" "$mount/$ins_ns") || rc=$?
        case "$rc" in
            0) ;;
            1) skipped="${skipped:+$skipped; }$(skipped_entry "$ins_ns" "$absent")" ;;
            *) return 2 ;;
        esac
    done <<< "$(instance_rows "$instances")"
    printf '%s\n' "$skipped"
}

# EVERY TICK OBSERVES THE CONNECTOR, and both ticks observe it HERE
# (backlog 0b7804f3; measured 2026-09-16 13:38Z). The retire verb for
# boss-gcp's hand-written connector (infra/gcp/retire-cloudflared.sh)
# proves the hand-over from the newest converge whose packet carries
# `cloudflared` + `tunnel_ingress`, and refuses one older than 120 min.
# Those fields were written only by a DEPLOYING converge; the no-op
# tick recorded `unchanged` and nothing about the connector, so on a
# quiet morning David's `--for-real` was refused — 'converge 2afe48e8
# completed 10:23:56 — 194 min ago, older than the 120 min ceiling'
# (ops-request 7d05cb04) — with no way to refresh the evidence except
# landing a car. Evidence that exists only when something ships is the
# wrong shape for a liveness fact. So the observation is ONE function,
# called by the deploying tick after its roll and by the unchanged
# tick before its exit 0, and `observed_on` says which.
#
# observe_connector K KM NS MANIFEST DEPLOY SKIPPED OBSERVED_ON
#   Records on the packet, through run_summary_field, and prints the
#   journal lines:
#     tunnel_ingress   render-tunnel-config.sh --summary for SKIPPED —
#                      the packet's own `instances_skipped` string, so
#                      the map names what the connector is serving (a
#                      skipped instance's hostname from the source)
#     cloudflared      connector_status for DEPLOY in NS, its Secret
#                      derived from the rendered MANIFEST (as KM sees it)
#     observed_on      `deploy` or `unchanged` — which tick looked
#   Returns 0 in every case, as connector_status does: the tunnel is
#   not what a converge delivers. The renderer is read from beside this
#   file — the checked-out tree this lib was sourced from — the idiom
#   instances-skipped.lib.sh uses for its own parser.
observe_connector() {
    local k="$1" km="$2" ns="$3" manifest="$4" deploy="$5" skipped="$6" observed_on="$7"
    local ingress connector
    ingress=$(BOSS_INSTANCES_SKIPPED="$skipped" "$(dirname "${BASH_SOURCE[0]}")/../cluster/render-tunnel-config.sh" --summary)
    connector=$(connector_status "$k" "$km" "$ns" "$manifest" "$deploy")
    run_summary_field tunnel_ingress "$ingress"
    run_summary_field cloudflared "$connector"
    run_summary_field observed_on "$observed_on"
    echo "cluster-deploy-runner: tunnel ingress: $ingress"
    echo "cluster-deploy-runner: cloudflared: $connector (observed on $observed_on)"
}

# EVERY TICK OBSERVES THE SITE, beside the connector (backlog e114238a;
# design b64c4377). Site ops by protocol — the tenant workflow
# publish-the-landing-page in david/algedonic-llc — closes its loop on
# the converge's RECORD of what it served, never on a belief: the
# publish step records `site_hash` = sha256 of site/index.html at the
# merge, and the dispatcher rule jobs.complete_step_matching completes
# the `live` step when a closed converge's run step carries the same
# value at `steps.run.site.hash`. So the converge reads the page the
# way a visitor's request reaches the gateway — `/` with `Host:
# <site>`, the header the tunnel connector forwards unchanged — and
# hashes the BODY it received, byte for byte. That equality holds
# because the gateway serves the file's bytes as read and rewrites
# nothing (boss-gateway site.rs `answer`, pinned by its own test), and
# because the body goes to a FILE here, never through a shell variable
# that would strip a trailing newline or choke on a NUL.
#
# THE REACH is measured, not assumed: the instance's gateway Service
# is a LoadBalancer (boss.yaml; prod pinned to 10.20.0.30, another
# instance's assigned by the pool), and its address is read off the
# live object — the same LAN the watchdog reaches the jobs API over
# (cluster-watchdog.sh, 10.20.0.34). Nothing here goes through the
# tunnel: an observation of the edge would be an observation of
# Cloudflare, and the fact the loop rests on is what the GATEWAY
# serves.
#
# NEVER FATAL, NEVER FAKED. The site is not what a train delivers, so
# an unreachable gateway records `unreachable (<curl's own words>)` and
# the tick goes on; a 404 (a tenant with no site/ yet) records the 404
# and the hash of THAT body — the status is the reader's to judge. An
# instance the secret gate skipped has no gateway running and is
# recorded unreachable for the reason the packet already names.
#
# NOR DOES IT HOLD THE TICK (review b843ec40 R1). Every cluster read
# here is bounded twice — kubectl's own --request-timeout, and a
# `timeout` around the whole command, because `$K` is a `docker run`
# and a client that never connects never reaches a request timeout —
# by BOSS_SITE_READ_TIMEOUT, 10 s, the bound each curl already carries.
# The reviewer sourced this lib under set -euo pipefail with a kubectl
# that slept on the ConfigMap read: the call never returned, and the
# summary was never written. A read that hits the bound is recorded as
# one that "did not answer within N s" and the observation goes on.
# The page phase also stops at an overall deadline,
# BOSS_SITE_OBSERVE_SECONDS (60 s from the start of observe_sites,
# checked before every ConfigMap and page read), recording
# `pages_unread` with how far it got — a serial bound per page is not
# a bound on a site with many pages.
#
# site_bounded — the seconds one cluster read may take.
site_bounded() { printf '%s\n' "${BOSS_SITE_READ_TIMEOUT:-10}"; }

# site_reach K NS — `ip:port` of Service boss-gateway in NS, or nothing
#   and rc 1 when the Service has no LoadBalancer address (not yet
#   assigned, not created, or a read the credential could not make —
#   none of which is an address the runner may guess), rc 2 when the
#   read did not answer within its bound.
site_reach() {
    local k="$1" ns="$2" addr rc=0 bound
    bound=$(site_bounded)
    # shellcheck disable=SC2086 # $k is a command line, split on purpose
    addr=$(timeout -k 5 "$bound" $k get svc boss-gateway -n "$ns" --request-timeout="${bound}s" \
        -o 'jsonpath={.status.loadBalancer.ingress[0].ip}:{.spec.ports[0].port}' 2>/dev/null) || rc=$?
    case "$rc" in
        0) ;;
        124 | 137) return 2 ;;
        *) addr="" ;;
    esac
    case "$addr" in
        '' | :*) return 1 ;;
    esac
    printf '%s\n' "$addr"
}

# EVERY READ HERE NAMES ITSELF with `x-boss-own-check`, so the gateway
# does not count it as a visit (boss-gateway visits.rs, item e3a18892).
#
# site_read ADDR SITE NS — one GET of `/` at ADDR with `Host: SITE`,
#   bounded to ten seconds, the body to a file. Prints ONE JSON object:
#     {host, namespace, http_status, bytes, hash, observed_at}   an answer
#     {host, namespace, unreachable, observed_at}                no answer,
#                                        `unreachable` being curl's words
site_read() {
    local addr="$1" site="$2" ns="$3" body code why rc=0 observed_at
    body=$(mktemp -t site-body.XXXXXX)
    observed_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    code=$(curl -q -sS --max-time 10 -o "$body" -w '%{http_code}' \
        -H "x-boss-own-check: converge" -H "Host: $site" "http://$addr/" 2>"$body.err") || rc=$?
    if [ "$rc" -ne 0 ]; then
        why=$(tr '\n' ' ' <"$body.err" | sed 's/[[:space:]]*$//')
        jq -nc --arg h "$site" --arg n "$ns" --arg u "${why:-curl exited $rc}" --arg t "$observed_at" \
            '{host: $h, namespace: $n, unreachable: $u, observed_at: $t}'
    else
        jq -nc --arg h "$site" --arg n "$ns" --arg s "$code" --arg b "$(wc -c <"$body")" \
            --arg x "$(sha256sum <"$body" | cut -d' ' -f1)" --arg t "$observed_at" \
            '{host: $h, namespace: $n, http_status: ($s | tonumber), bytes: ($b | tonumber), hash: $x, observed_at: $t}'
    fi
    rm -f "$body" "$body.err"
}

# EVERY STAGED PAGE, NOT ONLY `/` (backlog 96e171bf; design f89a241f
# D3). The tenant workflow publish-a-blog-post closes its `live` step on
# the converge's record of the POST, not of the landing page: the
# publish step records `site_hash` = sha256 of site/blog-<slug>.html at
# the merge, and the rule matches it against
# `steps.run.site.pages./blog-<slug>.html`. So beside `hash` (which
# stays the hash of `/`, and so publish-the-landing-page reads exactly
# what it did) the site object carries `pages` — `/<file>` to the
# sha256 of the body served for it — for every `.html` key of the
# `boss-site` ConfigMap: the pages the converge DELIVERED, read off the
# cluster, never a list re-derived from a checkout the unchanged tick
# does not hold. Each read is the visitor's: GET /<file> with the site
# Host, the body to a file, the same ten-second bound as `/`.
#
# A page that cannot be read records WHY in its place — `{unreachable:
# <curl's words>}` or `{http_status: N}` for any answer but 200 —
# never a hash, because the hash of a 404 body is not the hash of a
# page and a reader comparing hashes must not be handed one. A
# ConfigMap that cannot be read records `pages_unread` in kubectl's
# words. And nothing here is fatal: when `/` did not answer, no page is
# asked at all, so a dark gateway costs the tick one bound, not one per
# page.
#
# site_page ADDR SITE PATH — one GET of PATH at ADDR with `Host: SITE`.
#   Prints the JSON value `pages` records for PATH: the sha256 string
#   for a 200, `{http_status}` for any other answer, `{unreachable}` for
#   none.
site_page() {
    local addr="$1" site="$2" path="$3" body code why rc=0 out
    body=$(mktemp -t site-page.XXXXXX) || {
        jq -nc '{unreachable: "mktemp refused: no body file to read the page into"}'
        return 0
    }
    code=$(curl -q -sS --max-time 10 -o "$body" -w '%{http_code}' \
        -H "x-boss-own-check: converge" -H "Host: $site" "http://$addr$path" 2>"$body.err") || rc=$?
    if [ "$rc" -ne 0 ]; then
        why=$(tr '\n' ' ' <"$body.err" | sed 's/[[:space:]]*$//')
        out=$(jq -nc --arg u "${why:-curl exited $rc}" '{unreachable: $u}')
    elif [ "$code" = 200 ]; then
        out=$(jq -nc --arg x "$(sha256sum <"$body" | cut -d' ' -f1)" '$x')
    else
        out=$(jq -nc --arg s "$code" '{http_status: ($s | tonumber)}')
    fi
    rm -f "$body" "$body.err"
    printf '%s\n' "$out"
}

# site_pages K ADDR SITE NS DEADLINE — every `.html` key of ConfigMap
#   boss-site in NS, read through site_page while `date +%s` is before
#   DEADLINE. Prints ONE JSON object to merge into the site object:
#   `{pages: {"/<file>": <site_page value>, …}}`; `{pages_unread: <why>}`
#   when the ConfigMap could not be read in its bound or the deadline
#   had already passed; both, when the deadline passed part way.
site_pages() {
    local k="$1" addr="$2" site="$3" ns="$4" deadline="$5"
    local err files why f rc=0 pages='{}' bound total got=0
    local late="the site observation's ${BOSS_SITE_OBSERVE_SECONDS:-60} s deadline passed"
    bound=$(site_bounded)
    if [ "$(date +%s)" -ge "$deadline" ]; then
        jq -nc --arg u "$late before ConfigMap boss-site in $ns was read" '{pages_unread: $u}'
        return 0
    fi
    err=$(mktemp -t site-pages.XXXXXX) || {
        jq -nc --arg u "cannot read ConfigMap boss-site in $ns: mktemp refused" '{pages_unread: $u}'
        return 0
    }
    # shellcheck disable=SC2016,SC2086 # a go-template, not a shell expansion; $k is a command line
    files=$(timeout -k 5 "$bound" $k get configmap boss-site -n "$ns" --request-timeout="${bound}s" \
        -o 'go-template={{range $key, $v := .data}}{{$key}}{{"\n"}}{{end}}' 2>"$err") || rc=$?
    if [ "$rc" -ne 0 ]; then
        case "$rc" in
            124 | 137) why="did not answer within $bound s" ;;
            *) why=$(tr '\n' ' ' <"$err" | sed 's/[[:space:]]*$//') ;;
        esac
        rm -f "$err"
        jq -nc --arg u "cannot read ConfigMap boss-site in $ns: ${why:-kubectl exited $rc}" '{pages_unread: $u}'
        return 0
    fi
    rm -f "$err"
    total=0
    while IFS= read -r f; do
        case "$f" in *.html) total=$((total + 1)) ;; esac
    done <<< "$files"
    while IFS= read -r f; do
        case "$f" in *.html) ;; *) continue ;; esac
        if [ "$(date +%s)" -ge "$deadline" ]; then
            jq -nc --argjson p "$pages" --arg u "$late with $got of $total pages read" \
                '{pages: $p, pages_unread: $u}'
            return 0
        fi
        pages=$(printf '%s' "$pages" | jq -c --arg p "/$f" \
            --argjson v "$(site_page "$addr" "$site" "/$f")" '. + {($p): $v}')
        got=$((got + 1))
    done <<< "$files"
    jq -nc --argjson p "$pages" '{pages: $p}'
}

# site_unreachable SITE NS WHY — the same object for an instance that
#   was never asked.
site_unreachable() {
    jq -nc --arg h "$1" --arg n "$2" --arg u "$3" --arg t "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
        '{host: $h, namespace: $n, unreachable: $u, observed_at: $t}'
}

# observe_sites K INSTANCES SOURCE_NS SKIPPED
#   For every instance row (render-instance.sh --instances) whose ninth
#   column declares a site, reads it and records, through the run
#   summary:
#     site        the object above, for the SOURCE instance's site —
#                 the one the tenant rule reads as steps.run.site.* —
#                 or the first declared when the source declares none;
#                 an answered site also carries `pages` (site_pages)
#     sites       every declared site's object, keyed by host — only
#                 when more than one instance declares one
#     site_line   one line per instance, `; `-joined, in row order:
#                 `<site> → <ns>: HTTP <status>, <bytes> bytes, sha256
#                 <hash>` or `<site> → <ns>: unreachable (<why>)`
#   Records nothing when no instance declares a site, and returns 0 in
#   every case. SKIPPED is the packet's own `instances_skipped` string,
#   parsed by the one parser (instances-skipped.lib.sh).
observe_sites() {
    local k="$1" instances="$2" source_ns="$3" skipped="$4"
    local iname ins_ns _t _s _h _share _r _f site addr obj reason rc deadline
    local line="" sites='{}' first="" source_obj="" n=0
    deadline=$(($(date +%s) + ${BOSS_SITE_OBSERVE_SECONDS:-60}))
    # shellcheck source=infra/cluster/instances-skipped.lib.sh
    . "$(dirname "${BASH_SOURCE[0]}")/../cluster/instances-skipped.lib.sh"
    while IFS="$IFS_ROW" read -r iname ins_ns _t _s _h _share _r _f site; do
        [ -n "$site" ] || continue
        n=$((n + 1))
        reason=$(BOSS_INSTANCES_SKIPPED="$skipped" skip_reason "$ins_ns")
        rc=0
        if [ -n "$reason" ]; then
            obj=$(site_unreachable "$site" "$ins_ns" "$ins_ns skipped ($reason)")
        elif addr=$(site_reach "$k" "$ins_ns") || { rc=$?; false; }; then
            obj=$(site_read "$addr" "$site" "$ins_ns")
            # `false` asked for by name: silence from jq is not an
            # answered site, and no page is read on it (d96e38ab).
            if [ "$(printf '%s' "$obj" | jq -r 'has("unreachable")')" = false ]; then
                obj=$(printf '%s' "$obj" | jq -c \
                    --argjson p "$(site_pages "$k" "$addr" "$site" "$ins_ns" "$deadline")" '. + $p')
            fi
        elif [ "$rc" -eq 2 ]; then
            obj=$(site_unreachable "$site" "$ins_ns" "the read of Service boss-gateway in $ins_ns did not answer within $(site_bounded) s")
        else
            obj=$(site_unreachable "$site" "$ins_ns" "no LoadBalancer address on Service boss-gateway in $ins_ns")
        fi
        sites=$(printf '%s' "$sites" | jq -c --argjson o "$obj" '. + {($o.host): $o}')
        line="${line:+$line; }$(printf '%s' "$obj" | jq -r '
            "\(.host) → \(.namespace): " + (if .unreachable then "unreachable (\(.unreachable))"
                else "HTTP \(.http_status), \(.bytes) bytes, sha256 \(.hash)" end)')"
        [ "$ins_ns" = "$source_ns" ] && source_obj="$obj"
        [ -n "$first" ] || first="$obj"
    done <<< "$(instance_rows "$instances")"
    if [ "$n" -eq 0 ]; then
        echo "cluster-deploy-runner: site: no instance declares a site — nothing observed"
        return 0
    fi
    run_summary_json site "${source_obj:-$first}"
    if [ "$n" -gt 1 ]; then run_summary_json sites "$sites"; fi
    run_summary_field site_line "$line"
    echo "cluster-deploy-runner: site: $line"
}

# A DECLARED BROKER SECRET IS CREATED EMPTY WHEN IT IS ABSENT (backlog
# 51c98681; David 2026-09-16: no hand work unless absolutely required,
# and an empty object declared in the registry is not a credential).
#
# The credential broker's install phase PATCHes a value into its Secret
# and is deliberately NOT granted `create` — it cannot be name-scoped in
# RBAC, so the grant would be namespace-wide (boss-credential-broker.yaml).
# That left one hand act at the head of every machine rotation: "the
# Secret is pre-created empty, out-of-band, once". For the forge token
# it was done by hand; for the tunnel credential nobody had, so the
# connector waited in ContainerCreating and every converge recorded
# `cloudflared: skipped (secret absent: cloudflare-tunnel-credentials)`
# with nothing that would ever change it. The converge holds the admin
# credential, so the empty object is its to create — and ONLY the empty
# object: a value is the broker's, and a Secret that exists is never
# touched, whatever it holds.
#
# WHICH SECRETS is the broker's own declaration, not a list here and not
# a parse of the registry row's prose: every `credential.rotate.*` rule
# under infra/dispatcher/rules/ carries `secret_namespace` / `secret_name`
# as handler args, and those args are exactly what the handler writes
# (credential_issuer.rs `write_key`). Reading them means the converge
# creates the Secret the broker will fill, by construction; a second
# copy on the registry row would be the pair §9a says drifts. The tree
# is the converging checkout, so no read of the system of record is
# needed to know what to create (an arm that needs the patient is not
# an arm).
#
# broker_secrets RULES_DIR
#   ns<TAB>name for every Secret a broker rule declares, sorted, unique.
#   Read with grep/sed, not a TOML parser (roles.toml's rule): the
#   `handler = "…"` line names the handler, the `args = { … }` line that
#   follows it carries the Secret as two string LITERALS — the expr
#   spelling is `"\"boss\""`. An `also_in_namespaces` literal on the same
#   line (comma-separated) declares the same Secret name in each of those
#   namespaces too — the machine token's copy for the dev pod's doors
#   (design 6805c764, car 3). A broker rule whose Secret is not a literal
#   (a metadata expression, an absent arg) is a NAMED refusal on stderr
#   and return 1: the converge cannot know what to create and must not
#   guess; the readable declarations are still printed.
broker_secrets() {
    local dir="$1" f line handler="" ns name also found="" bad=0
    local -a extra=()
    for f in "$dir"/*.toml; do
        [ -f "$f" ] || continue
        while IFS= read -r line; do
            case "$line" in
                'handler = "'*)
                    handler=${line#handler = \"}
                    handler=${handler%%\"*} ;;
                'args = '*)
                    case "$handler" in
                        credential.rotate.*|credential.prepare.*) ;;
                        *) continue ;;
                    esac
                    ns=$(sed -nE 's/.*secret_namespace = "\\"([^"\\]+)\\"".*/\1/p' <<< "$line")
                    name=$(sed -nE 's/.*secret_name = "\\"([^"\\]+)\\"".*/\1/p' <<< "$line")
                    # `also_in_namespaces` (design 6805c764, car 3): the
                    # SAME Secret name in each listed namespace, which the
                    # handler writes in step with the first — a pod mounts
                    # only its own namespace's Secrets. Comma-separated.
                    also=$(sed -nE 's/.*also_in_namespaces = "\\"([^"\\]+)\\"".*/\1/p' <<< "$line")
                    if [ -z "$ns" ] || [ -z "$name" ]; then
                        echo "cluster-deploy-runner: $f: rule handler $handler declares no literal secret_namespace / secret_name — cannot know which Secret to create" >&2
                        bad=1
                    else
                        found="$found$ns"$'\t'"$name"$'\n'
                        IFS=',' read -ra extra <<< "$also"
                        for ns in "${extra[@]}"; do
                            ns="${ns// /}"
                            [ -z "$ns" ] || found="$found$ns"$'\t'"$name"$'\n'
                        done
                    fi
                    handler="" ;;
            esac
        done < "$f"
    done
    [ -z "$found" ] || printf '%s' "$found" | LC_ALL=C sort -u
    return $bad
}

# ensure_declared_secrets K RULES_DIR
#   For each Secret broker_secrets declares: absent → create it EMPTY
#   (`kubectl -n NS create secret generic NAME`, no --from-* of any kind,
#   so the object carries no data until the broker's install phase
#   fills it); present → nothing, whatever it holds; a read the
#   credential cannot make, or a create that fails → named with kubectl's
#   reason, and NOT created — a Forbidden read is a refusal, not an
#   absence. Prints exactly one line for the converge packet:
#     created NS/NAME, … | present NS/NAME, … | cannot NS/NAME (REASON), …
#   (each part only when non-empty; `none declared` when no broker rule
#   exists; `unreadable declaration` appended when broker_secrets refused
#   one — the details are on stderr). Returns 0 in every case: the line
#   is the verdict, the car's probe reads it, and a Secret the broker
#   fills is not what a train delivers, so it must not hold the converge.
ensure_declared_secrets() {
    local k="$1" dir="$2" declared ns name answer out created="" present="" cannot="" unreadable=0
    declared=$(broker_secrets "$dir") || unreadable=1
    while IFS=$'\t' read -r ns name; do
        [ -n "$name" ] || continue
        answer=$(secret_presence "$k" "$ns" "$name")
        case "$answer" in
            present) present="${present:+$present, }$ns/$name" ;;
            absent)
                if out=$($k -n "$ns" create secret generic "$name" 2>&1); then
                    created="${created:+$created, }$ns/$name"
                    echo "cluster-deploy-runner: created Secret $ns/$name, empty — the broker's install phase fills it" >&2
                else
                    cannot="${cannot:+$cannot, }$ns/$name ($(head -n 1 <<< "$out"))"
                    echo "cluster-deploy-runner: could not create Secret $ns/$name — $out" >&2
                fi ;;
            *)  cannot="${cannot:+$cannot, }$ns/$name (${answer#cannot: })"
                echo "cluster-deploy-runner: cannot read Secret $ns/$name — ${answer#cannot: }; not creating it" >&2 ;;
        esac
    done <<< "$declared"
    local line=""
    [ -z "$created" ] || line="created $created"
    [ -z "$present" ] || line="${line:+$line | }present $present"
    [ -z "$cannot" ] || line="${line:+$line | }cannot $cannot"
    [ "$unreadable" = 0 ] || line="${line:+$line | }unreadable declaration (see the journal)"
    echo "${line:-none declared}"
    return 0
}

# converge_held HOLD_FILE — an operator's hold stands: print its reason
# and return 0; no hold, return 1. The runner asks before it builds.
#
# ANYTHING STANDING AT THE PATH HOLDS (backlog d94d287e). The runner
# read as david what root wrote (it is root too since 683d7fe9, and the
# rule stays: it costs nothing); a hold that stands and cannot be read
# used to fail `cat` and pass as "no hold", so the roll went ahead
# against a human's stop. Unreadable is held, and says why.
#
# AN UNSEARCHABLE DIRECTORY HOLDS TOO (review F3 of d94d287e). When david
# cannot search the hold's directory, `[ -e ]` answers false exactly as
# it does for no hold at all, so that case is told apart before "no hold"
# is answered. And what stands there is NAMED: a directory, a socket or
# a FIFO at the path is not an unreadable hold.
converge_held() {
    local f="$1" d who kind
    d="$(dirname -- "$f")"
    who="$(id -un 2>/dev/null || id -u)"
    if [ -e "$f" ] || [ -L "$f" ]; then
        if [ -f "$f" ] && cat -- "$f" 2>/dev/null; then
            return 0
        fi
        if [ -f "$f" ]; then
            echo "a hold stands at $f but cannot be read as $who — held until it is released"
        else
            kind="$(stat -c %F -- "$f" 2>/dev/null || echo "something")"
            echo "a $kind stands at $f, where the hold lives — held until it is removed"
        fi
        return 0
    fi
    if [ -d "$d" ] && [ ! -x "$d" ]; then
        echo "the hold's directory $d cannot be searched as $who, so whether a hold stands cannot be read — held"
        return 0
    fi
    case "$(LC_ALL=C stat -- "$d" 2>&1 >/dev/null)" in
        *"Permission denied"*)
            echo "the hold's directory $d cannot be reached as $who, so whether a hold stands cannot be read — held"
            return 0 ;;
    esac
    return 1
}

# converge_hold_report HOLD_FILE REASON MAIN_SHA CLUSTER_AT — what a
# HELD tick owes the record: the runner calls it between
# `converge_held` and its exit 0. Three things, each of which was
# missing (delta review aa901496 of car 14142ab6, N1 and the ALARM
# note; backlog 62b09c57).
#
# 1. WHAT THE HOLD KEEPS BACK, SAID AT THE POINT OF REFUSAL: the build
#    and the roll. The cluster stays on CLUSTER_AT (the converge's stamp)
#    and main is at MAIN_SHA. Until backlog 683d7fe9 the converge
#    checked out a clone of its own, and a held tick exited before that
#    checkout — so the rollback runbook (OPERATIONS.md, failure mode 9)
#    had its reader wait for a checkout that a hold never moved. The
#    converge runs from root's tree now, which follows main hold or no
#    hold; there is no checkout a hold keeps back.
#
# 2. THE HOLD ON THE TICK'S OWN PACKET. A held tick the TIMER started
#    answers no ops-request, and its maintenance-cluster-converge packet
#    closed `result: ok` carrying nothing: a held converge and a healthy
#    one read the same off the host. converge_held, held_since,
#    held_for_s, cluster_at and main_at ride the run step now. The age
#    is the hold file's own mtime — `hold` writes the file whole, so
#    placing it again restarts the clock — read without following a link.
#
# 3. A HOLD THAT OUTLIVES ITS PURPOSE REACHES SOMEONE, ONCE. A hold is a
#    decision, not a failure: the tick exits 0 and stays that way, so no
#    `failed` close exists for a rule to judge. Past
#    BOSS_FORGE_HOLD_ALARM_S (six hours: longer than the data move and
#    the database switch that place a hold around their own work, short
#    enough that a forgotten one costs an afternoon of unrolled trains
#    and not a week) this raises ONE alert through the converge's own
#    door (tenant_check_alert: filed when the record answers, kept and
#    replayed when it does not). One per HOLD, not per tick: the marker
#    names the hold it was raised for by mtime and inode, in the
#    converge's state directory. It is reached only
#    on a tick where main has MOVED and the hold stopped the roll, which
#    is when a forgotten hold starts to cost something.
#
# It cannot fail a tick: every read that can fail has a named answer
# (`unknown`, `unreadable`), and it returns 0.
converge_hold_report() {
    local f="$1" reason="$2" main="$3" at="$4"
    local bound="${BOSS_FORGE_HOLD_ALARM_S:-21600}"
    local marker="${BOSS_FORGE_HOLD_ALERTED:-$CONVERGE_STATE/hold-alarm-raised}"
    local mtime now age since key where alarm hours no_mtime=""
    # Each read that can fail has its own name; none is ever taken for
    # an empty answer or a zero. The stamp is `none` before a first
    # converge and is said as that.
    [[ "$at" =~ ^[0-9a-f]{7}$ ]] || at="none"
    now="$(date +%s)"
    mtime="$(stat -c %Y -- "$f" 2>/dev/null)" || no_mtime=1
    age="unknown" since="unknown" key=""
    if [ -z "$no_mtime" ] && [[ "$mtime" =~ ^[0-9]+$ ]]; then
        age=$(( now > mtime ? now - mtime : 0 ))
        since="$(date -u -d "@$mtime" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null)" || since="unknown"
        key="$mtime:$(stat -c %i -- "$f" 2>/dev/null)" || key=""
    fi

    echo "cluster-deploy-runner: converge HELD — $reason — main at ${main:0:7} not built or rolled (release-converge lifts it)" >&2
    where="the cluster stays on build $at while the hold stands; root's tree is at main (${main:0:12}), which a hold does not keep back — only the build and the roll wait on it"
    echo "cluster-deploy-runner: held since $since ($age s); $where" >&2
    run_summary_field converge_held "$(printf '%s' "$reason" | cut -c1-600)"
    run_summary_field held_since "$since"
    run_summary_field held_for_s "$age"
    run_summary_field cluster_at "$at"
    run_summary_field main_at "$main"

    if ! [[ "$bound" =~ ^[0-9]+$ ]]; then
        alarm="never: BOSS_FORGE_HOLD_ALARM_S ('$bound') is not a number of seconds"
    elif [ "$age" = "unknown" ] || [ -z "$key" ]; then
        alarm="not judged: the hold at $f could not be aged"
    elif [ "$age" -lt "$bound" ]; then
        alarm="not due: $age s of $bound s"
    elif [ "$(cat -- "$marker" 2>/dev/null)" = "$key" ]; then
        alarm="already raised for this hold ($marker)"
    else
        hours=$(( age / 3600 ))
        tenant_check_alert "cluster converge HELD for $hours h: main at ${main:0:7} is not rolled" \
            "The cluster converge on the forge has been held since $since ($age s, past the $bound s after which a standing hold is reported). Reason, as the hold file gives it: $(printf '%s' "$reason" | cut -c1-300). Forge main is at $main and is not built or rolled onto the cluster while the hold stands; the cluster is on build $at. If the hold has done its work: boss ops forge release-converge. If it still stands for a reason, close this item saying so — it is raised once per hold, and every held tick's maintenance-cluster-converge packet carries converge_held and held_for_s."
        if printf '%s\n' "$key" > "$marker" 2>/dev/null; then
            alarm="raised at $age s (bound $bound s)"
        else
            alarm="raised at $age s (bound $bound s); $marker could not be written, so the next held tick raises it again"
        fi
    fi
    echo "cluster-deploy-runner: hold alarm — $alarm" >&2
    run_summary_field hold_alarm "$alarm"
    return 0
}

# THE RUN ANSWERS THE PACKET THAT ASKED FOR IT (backlog d66f92b2).
#
# The `converge` ops verb (converge-now.sh) starts this unit with
# `systemctl start --no-block`, which returns 0 the moment systemd
# accepts the job — so the ops-request closed `answered` on 2026-09-07
# 22:01 while the run it started died a second later on a git lock.
# The verb now leaves the requesting packet's id in an inbox in the
# converge's state directory (CONVERGE_STATE/requests, forge-defaults.sh;
# it was the checkout owner's .git until backlog 683d7fe9 moved the
# converge to root); the runner takes the inbox when it starts and,
# when it ends, PATCHes each request with the outcome. Best-effort,
# never fatal: visibility must not block the executor (the-executor-
# never-waits-on-its-visibility), and the maintenance packet's
# ExecStopPost verdict is the record either way.

# take_converge_requests STATE INBOX — move every id in the named inbox into
# this run's file. Idempotent (the run that the first one hands over to
# runs it again and finds the inbox already taken).
take_converge_requests() {
    local inbox="${2:?take_converge_requests needs its configured inbox}" mine="$1/requests.run"
    [ -f "$inbox" ] || return 0
    cat "$inbox" >> "$mine" && rm -f "$inbox"
}

# report_rolled STEP_SCRIPT SHA [ROLL_WINDOW_FIELDS...] — say THAT THE
# ROLL HAPPENED the moment it did (backlog 090720c3). Writes `rolled`
# (the full sha), `rolled_at` and available window fields onto its own
# maintenance packet's open `run` step through the metadata-only door.
# The dispatcher
# rule complete-train-converged-on-runner-rolled reacts to that write
# and converges the train that merged SHA.
#
# WHY NOW AND NOT AT THE END. Everything else this run knows reaches its
# packet through the run summary, which ExecStopPost hands boss-step when
# the WHOLE run ends — after the other instances, the verification and
# the orphan sweep. A train waited for that, and then for the conductor's
# next two-minute reconcile: measured 2026-10-18 over 51 trains, 72 s p50
# and 138 s p90 of track time after the cluster already served the merge.
#
# BOSS_RUN_SUMMARY_FILE IS NOT HANDED OVER. boss-step reads and deletes
# the summary it is given; mid-run that would take the run's facts so
# far and leave ExecStopPost a summary without them. The same two keys
# are put in the summary as well, so a write the record refused now is
# recovered when the run ends (a later write of the same step re-fires
# the rule; it is idempotent).
#
# Visibility, never a precondition (the unit's `ExecStartPre=-`, said
# again here): the roll is real whatever the record answers, so a refused
# write is one line and the run goes on.
#
# BOUNDED, because this runs inside ExecStart (review ffb8efa0, B1).
# boss-step.sh sends through boss-api-curl.sh, which sets no --max-time
# and re-sends a refused connect for 150 s, so a jobs API that accepts
# the connection and never answers held the converge until
# TimeoutStartSec=90min: the later stages never ran, the run was
# recorded failed, and the converge carrying the fix could not start.
# Every other mid-run read here is bounded (5, 10, 15 s). So the whole
# write gets BOSS_REPORT_ROLLED_TIMEOUT seconds (default 20) and its
# refused-connect window ends inside that, at a third of it; the source
# instance has just answered its rollout, so the window is for a blip,
# and anything the bound cuts is still carried by the summary.
report_rolled() {
    local step_script="$1" sha="$2" at
    shift 2
    local bound="${BOSS_REPORT_ROLLED_TIMEOUT:-20}"
    case "$bound" in '' | *[!0-9]* | 0) bound=20 ;; esac
    at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    run_summary_field rolled "$sha"
    run_summary_field rolled_at "$at"
    if timeout -k 5 "$bound" env -u BOSS_RUN_SUMMARY_FILE BOSS_STEP_METADATA_ONLY=1 \
        BOSS_API_RETRY_DEADLINE=$((bound / 3)) \
        "$step_script" maintenance-cluster-converge run "rolled=$sha" "rolled_at=$at" "$@"; then
        echo "cluster-deploy-runner: reported rolled=$sha at $at on this run's packet"
    else
        echo "cluster-deploy-runner: could not record rolled=$sha on this run's packet now (refused, or no answer within ${bound}s) — the run summary carries it to the end of the run, and the conductor's reconcile converges the train meanwhile" >&2
    fi
    return 0
}

# answer_converge_requests STATE KEY VALUE — PATCH {KEY: VALUE} onto the
# metadata of every ops-request this run was started for, then forget
# them. Only well-formed job ids are sent (a malformed line is logged
# and dropped); a missing BOSS_JOBS_URL or an unreachable API is one
# loud line, and the run's exit status is untouched.
answer_converge_requests() {
    local key="$2" value="$3" mine="$1/requests.run" id body code
    [ -f "$mine" ] || return 0
    if [ -z "${BOSS_JOBS_URL:-}" ]; then
        echo "cluster-deploy-runner: BOSS_JOBS_URL unset — cannot annotate the request(s) that started this run ($key: $value)" >&2
        rm -f "$mine"; return 0
    fi
    value=$(printf '%s' "$value" | tr -d '"\\' | tr '\n' ' ')
    body=$(printf '{"%s":"%s"}' "$key" "$value")
    # THE MACHINE TOKEN IS PRESENTED, NEVER REQUIRED (design 6805c764;
    # backlog 2710c8fc). This runs INSIDE the runner's EXIT trap
    # (_finish), after the reader's chained cleanup has already removed
    # any directory opened earlier — so the header is made here, and
    # closed by hand below, because a trap set while the EXIT trap runs
    # never fires and the 0600 file would outlive the run
    # (infra/lib/secret-header.sh secret_header_close). No reader, no
    # slot, a refused slot, a host off the estate's list or a file that
    # cannot be made: the annotation goes out unstamped, as before, and
    # the run's exit status is untouched either way.
    local CDL_MT_HDR=""
    if declare -F machine_token_header >/dev/null; then
        machine_token_header CDL_MT_HDR "$BOSS_JOBS_URL" || CDL_MT_HDR=""
    fi
    while IFS= read -r id; do
        case "$id" in
            "") continue ;;
            *[!0-9a-fA-F-]*)
                echo "cluster-deploy-runner: ignoring a malformed request id in $mine" >&2; continue ;;
        esac
        code=$(printf '%s' "$body" | curl -q -s -o /dev/null -w '%{http_code}' --max-time 15 \
            -X PATCH -H 'content-type: application/json' \
            ${CDL_MT_HDR:+-H "$CDL_MT_HDR"} \
            -H 'x-boss-user: {"id":"automation:cluster-deploy-runner","role":"platform-admin","access_tier":"operator"}' \
            --data-binary @- "$BOSS_JOBS_URL/api/jobs/$id/metadata") || code="unreachable"
        case "$code" in
            2*) echo "cluster-deploy-runner: request ${id:0:8} annotated $key: $value" ;;
            *)  echo "cluster-deploy-runner: could not annotate request ${id:0:8} ($key: $value) — API said $code; its maintenance packet still carries the verdict" >&2 ;;
        esac
    done < "$mine"
    if declare -F secret_header_close >/dev/null; then secret_header_close; fi
    rm -f "$mine"
}

# carry_converge_state — the converge's stamps, carried ONCE from the
# home of the account it ran as until backlog 683d7fe9 (david) into
# CONVERGE_STATE, root's (forge-defaults.sh).
#
# WHY IT MATTERS. The stamp is what the apply pins the boss image to: with
# none, manifests_with_image leaves the manifest's PLACEHOLDER tag in the
# applied copy, and the apply rolls the cluster onto an image that does
# not boot — the 2026-09-05 shape. It is also the build the watchdog and
# rollback-to roll to by name. A converge that moved and lost it would
# take the cluster down on its first deploy.
#
# WHY THE FIRST ROOT RUN AND NOT THE INSTALLER, which carried the
# watchdog's state. The run already under way when forge-converge swaps
# this unit's file is still the old account's, and it may write its stamp
# AFTER any carry the installer made; systemd starts no second run of a
# oneshot while one is active, so the first root run is the first moment
# the old stamps are final.
#
# READ AS DATA FROM ANOTHER ACCOUNT, as install.sh reads the watchdog's:
# a regular file of its own, bounded, one line, carried only when it is
# exactly a build name (seven hex) and never printed otherwise. That
# account could plant a name here; it is the account that ran this
# converge, and so wrote this stamp, until this run. ONCE: the marker
# records that the carry ran, and nothing reads that home again. Not
# carried: a per-instance quarantine (`last-failed.<ns>`) — lost, the
# instance's next roll is retried, which is what removing it by hand did
# — a request a `converge` left in the old inbox, and the old alert spool
# (the converge's unit names a new one; the journal has every alert).
carry_converge_state() {
    local old="${BOSS_FORGE_LEGACY_STATE_HOME:-/home/david}" name file val unread carried=""
    [ ! -e "$CONVERGE_STATE/.carried" ] || return 0
    install -d -m 0700 -- "$CONVERGE_STATE" || return 0
    while IFS=: read -r name file; do
        [ ! -e "$CONVERGE_STATE/$name" ] || continue
        { [ -f "$old/$file" ] && [ ! -L "$old/$file" ]; } || continue
        unread=""
        val="$(timeout 5 head -c 64 -- "$old/$file" 2>/dev/null | awk 'NR == 1')" || unread=1
        if [ -z "$unread" ] && [[ "$val" =~ ^[0-9a-f]{7}$ ]]; then
            printf '%s\n' "$val" > "$CONVERGE_STATE/$name" && carried="$carried $name"
        else
            echo "cluster-deploy-runner: $old/$file does not hold a build name — not carried (and not printed)" >&2
        fi
    done <<'CARRY'
last-built:.boss-last-built
last-failed:.boss-last-failed
last-build-failed:.boss-last-build-failed
CARRY
    date -u +%Y-%m-%dT%H:%M:%SZ > "$CONVERGE_STATE/.carried"
    echo "cluster-deploy-runner: the converge's state moved to $CONVERGE_STATE; carried from $old:${carried:- nothing (no stamp stood there)}"
    run_summary_field converge_state "moved to $CONVERGE_STATE; carried:${carried:- nothing}"
}

# One read-only observation stage for unchanged images, including data arrivals.
# No apply, image patch, Secret creation or provider publication happens here.
observe_deployed_surfaces() {
    local directory source_ns ko skipped instances
    STAGE="observe connector"
    directory=$(mktemp -d -t cluster-deploy-observe.XXXXXX) || return 1
    if ! "$REPO/infra/cluster/render-instance.sh" --all "$directory"; then
        rm -rf "$directory"; return 1
    fi
    source_ns=$("$REPO/infra/cluster/render-instance.sh" --source) || { rm -rf "$directory"; return 1; }
    instances=$("$REPO/infra/cluster/render-instance.sh" --instances) || { rm -rf "$directory"; return 1; }
    ko=$(kubectl_seeing "$directory") || { rm -rf "$directory"; return 1; }
    skipped=$(instances_skipped_by_gate "$K" "$ko" "$source_ns" "$instances" /manifests) || {
        echo "cluster-deploy-runner: cannot tell which instances are skipped — a Secret read the credential could not make; no connector observation is claimed" >&2
        rm -rf "$directory"; return 1
    }
    observe_connector "$K" "$ko" "$source_ns" "/manifests/$source_ns/cloudflared.yaml" cloudflared "$skipped" unchanged || { rm -rf "$directory"; return 1; }
    observe_sites "$K" "$instances" "$source_ns" "$skipped" || { rm -rf "$directory"; return 1; }
    rm -rf "$directory"
}

# A data delivery does not owe a cluster mutation or cluster credential. Keep
# its independent liveness reads, including their complete failure streams and
# explicit unread result, without manufacturing connector or site evidence.
observe_data_surfaces() { # root-owned state directory
    local state="$1" attempt rc=0 record
    attempt=$(mktemp -d "$state/data-observation.XXXXXXXX") || {
        run_summary_json delivery_side_observations '{"schema":1,"state":"unread","reason":"cannot retain observation originals"}'
        return 0
    }
    if ! : > "$attempt/stdout" || ! : > "$attempt/stderr"; then
        run_summary_json delivery_side_observations '{"schema":1,"state":"unread","reason":"cannot retain observation streams"}'
        return 0
    fi
    record=$(jq -n --arg stdout "$attempt/stdout" --arg stderr "$attempt/stderr" \
        '{schema:1,state:"unconfirmed",exit:null,stdout:$stdout,stderr:$stderr}') || return 0
    printf '%s\n' "$record" > "$attempt/receipt.json"
    run_summary_json_file delivery_side_observations "$attempt/receipt.json"
    (require_cluster_credentials && observe_deployed_surfaces) > "$attempt/stdout" 2> "$attempt/stderr" || rc=$?
    record=$(printf '%s' "$record" | jq --argjson exit "$rc" \
        '. + {state:(if $exit == 0 then "completed" else "unread" end),exit:$exit}') || return 0
    printf '%s\n' "$record" > "$attempt/receipt.json"
    run_summary_json_file delivery_side_observations "$attempt/receipt.json"
    printf 'data delivery side observations: %s\n' "$record"
    [ "$rc" -eq 0 ] || cat "$attempt/stdout" "$attempt/stderr" >&2
    return 0
}
