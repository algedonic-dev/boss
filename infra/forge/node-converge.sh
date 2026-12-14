#!/usr/bin/env bash
# node-converge.sh — apply ONE node's declared Talos patch, through a
# rendered dry-run a passkey signs. The ops verbs `plan-a-node-converge`
# (--plan) and `node-converge` (the write).
#
#   node-converge.sh --plan <node> <tree-sha>
#   node-converge.sh <node> <tree-sha> <plan-sha256>
#
# WHY IT EXISTS (backlog 9d56c616; design 1bc4b4ed, David 2026-09-12).
# The design decided that cluster management runs on an internal host and
# that the ONE bounded Talos act is `node-converge <node>`: a dry run of
# the per-node file the repo declares (infra/cluster/talos/patches/, the
# non-secret entries; PKI stays in /etc/boss-ops), the diff recorded on
# the packet, then the apply. Until this verb that was `talosctl patch
# machineconfig` typed by hand with the admin talosconfig — on 2026-09-30
# for w-1's second NVMe (disk car 52ea56ac), David asked why the agent
# could not run it and chose "do both": he typed it once, and this is the
# door for every node change after it. Reboot, upgrade, reset and etcd
# membership NEVER become verbs, and this one cannot do any of them.
#
# THE SHAPE is design 17835005's, as shutdown-node's and
# set-longhorn-drain-policy's: the verb file declares requires_approval
# and names plan-a-node-converge as its plan_verb, so the runner renders
# this script's --plan onto the request's approve step and hands the
# write sha256 of the SIGNED plan. The write re-renders — a fresh dry run
# — and applies nothing unless today's plan hashes to the approved one.
#
# THE BOUND is this script's, never a parameter:
#   * THE NODE is one the estate registry declares (not retired, one IPv4
#     literal) with a Talos role, and the cluster agrees — the registry's
#     address as the Node's InternalIP, and a control-plane label exactly
#     when the registry says talos-control-plane (cluster-node-lib.sh's
#     node_require_talos and node_agree_cluster). A control plane is
#     admitted, and only this verb admits one: design 1bc4b4ed converges
#     every node that has a declaration, and bounds the ACT instead.
#     The live config must also name the node as its hostname
#     (check-declared.sh refuses any other).
#   * THE PATCH is infra/cluster/talos/patches/<node>.yaml read out of git
#     at the named commit — never a free path, never patch text from the
#     packet. The commit is a full 40-hex sha on the history this checkout
#     converged to (an ancestor of HEAD), and the file it holds must be
#     the very blob HEAD holds: applying an older declaration would
#     regress the node, so a declaration that changed since the named
#     commit is refused, naming the blob HEAD carries.
#   * THE DECLARATION IS IN CANONICAL FORM (check-declared.sh, review
#     a7fa61ec): byte-identical, less comments and blank lines, to the
#     one block form the check re-emits from what it parsed. The check
#     and Talos's yaml.v3 read different structure from one text three
#     times (a selector's text, a comment ended by LS, a `--- {…}` line
#     that was a whole document to Talos); canonical form closes that
#     class, so every bound below judges the structure Talos will apply.
#   * EVERY ENTRY IT DECLARES IS ONE THE READ-BACK CAN READ
#     (check-declared.sh --only-read-classes): an effect nobody could read
#     is an effect nobody could prove, so it is refused before any door
#     opens. A UserVolumeConfig document is read back by name (disk car
#     52ea56ac taught the check) and so may be applied — but only when
#     its diskSelector is in check-declared.sh's ALLOWLIST grammar:
#     `term (&& term)*`, each term exactly `!system_disk` or
#     `disk.<field> <op> <number or plain string>`, exactly one
#     `!system_disk`, and no parentheses, brackets, comments or newlines
#     (review be5ba8f7 finding 1: a text search for the term was bypassed
#     by a negated group, a compared group, a CEL comment, a string
#     literal and a list). Any other document kind is refused.
#   * NO REBOOT. Both the dry run and the apply run `--mode=no-reboot`,
#     so Talos itself refuses a change it cannot apply live ("can't be
#     applied in immediate mode", refused naming the changed lines of the
#     diff Talos attaches, backlog 164d6ffe); and the dry
#     run's own summary must read exactly "Applied configuration without
#     a reboot" or the plan is refused.
#   * STAGED, NEVER A REBOOT (backlog 61934727; David, approval 26da759c
#     option A, 2026-12-10). Talos v1.13.8 will not CREATE a machine.files
#     entry in immediate mode: w-4's narrowed patch (its gate marker file
#     and the /var/local/gate bind) was refused so (ops-request 52d0e9f9).
#     So when Talos refuses a NARROWED patch's no-reboot dry run in its own
#     immediate-mode words, the plan renders that same patch STAGED
#     (`--mode=staged`: Talos stores it as the config the node boots next,
#     and the running node does not change), under every bound above, its
#     own two dry runs reading "Staged configuration to be applied after
#     the next reboot", and its diff ADDITIONS ONLY. The signed bytes say
#     it is staged, that it takes effect at the next reboot, Talos's
#     refusal of it live, and that the live read-back waits for the
#     reboot — which is reboot-node's own plan and passkey, never this
#     verb. talosctl patches the RUNNING config, so a stored config that
#     already differs from it is refused: either this patch is already
#     staged (the reboot is next) or another change is pending, which a
#     staged apply would silently drop. A whole declaration (a fresh node)
#     is never staged: only a patch whose every entry reads ABSENT live,
#     narrowed past every live one, is.
#   * NO SECOND COPY. Talos's strategic merge APPENDS a list entry it
#     cannot key (README.md beside the patches: that is how w-1's seed
#     file entry came to be doubled). So if any declared entry is already
#     live, the whole declaration is NEITHER DRY-RUN NOR APPLIED: the plan
#     NARROWS it FIRST to the entries that read ABSENT live
#     (check-declared.sh --absent, re-emitted from the declared values in
#     canonical form; backlog 9cf1673d, built for 67e98635, when w-1's
#     image-GC pair could not reach the node because its seed file, mount,
#     mirror and gate volume were live). First, because the copy Talos
#     would append can be a change it refuses outright in no-reboot mode:
#     the first live plan dry-ran w-1's whole declaration before narrowing,
#     and Talos refused it over a second seed files entry, so the narrowed
#     patch was never built (backlog a3b1084f, ops-request fa6fd412). The
#     narrowed patch is judged as a declaration of its own — read classes,
#     its own two dry runs, once with it and once with it applied twice —
#     and every entry of it reads ABSENT, so it adds each once. It is
#     refused instead, before any dry run, when a declared entry DRIFTs
#     (adding cannot fix a drift, and narrowing past one would call the
#     node converged) or when nothing is absent (the patch could only add
#     a second copy). Only a node with every entry ABSENT has its whole
#     declaration dry-run, once and twice: when the two differ the patch
#     appends, and the plan says so. The live
#     entries are working config and stay: nothing here deletes one, and a
#     DOUBLED entry is left as found (review 9cb9af67, findings 1 and 2).
#   * ONLY THE KUBELET KEYS DECLARED TODAY under extraConfig (the image-GC
#     pair, check-declared.sh's EXTRA_CONFIG_KEYS): extraConfig passes any
#     KubeletConfiguration key to the kubelet, anonymous auth and
#     authorization mode among them (finding 10).
#   * ONLY THE LONGHORN TAG under nodeAnnotations (check-declared.sh's
#     NODE_ANNOTATION_KEYS, backlog e14a472d): Talos writes any annotation
#     it is given onto the Node, and Longhorn's default-disks-config
#     annotation would CREATE disks wherever it names.
#   * ONLY THE EXACT MODEL under install (check-declared.sh's
#     INSTALL_SELECTOR_KEYS and INSTALL_MODEL, backlog 25d682bd): the
#     install disk named by what it is, never the kernel name, wipe or
#     image, and no glob, so it matches one disk or none.
#   * ONLY THE DISK TALOS IS INSTALLED ON (backlog 665d807b). A selector
#     naming the node's other drive passed every check above, and the next
#     install or upgrade would have wiped that drive. So whenever the
#     declaration names an install model, and before any dry run, Talos's
#     systemdisk and whole disks inventory are read and
#     install-disk-observation.py must find that model on the system disk
#     and on no other; another disk's model, a model two disks share, and
#     an observation unread or malformed are each refused. It is judged
#     even when the selector is already live and narrowed out of the patch:
#     a wrong selector that reads MATCH is the one the next upgrade obeys.
#     The disk and model are in the signed bytes, so an apply re-reads them.
#   * SOMETHING TO DO. A dry run that changes nothing is refused — so an
#     applied plan re-renders to a refusal: at most once.
#
# THE PLAN (stdout; sha256 on stderr as `plan-sha256:`) names the node,
# its address, estate role and Node uid, the file, commit and blob, the
# one command, the declaration's own text, the node read against the
# declaration now (check-declared.sh), Talos's dry-run summary, whether
# the patch is idempotent, and Talos's config diff.
#
# NO CREDENTIAL IS EVER PRINTED. A machine config carries the cluster's
# CA keys and join tokens, and Talos's diff is a unified diff of the
# WHOLE config with three lines of context — context that can land on a
# token. So the diff is rendered with every context line reduced to its
# key (`token: …`), and a changed line whose key names a credential
# (token, key, crt, ca, secret, password, …), or whose value is shaped
# like a credential (CREDENTIAL_SHAPES below), refuses the plan naming the
# line number and the key, never the value. talosctl's words on a failure
# are printed with any such run withheld. The live config itself is only
# ever piped into check-declared.sh, and its findings reach the plan and
# the failure line as a verdict and a key each — never the live values it
# prints beside them (review 9cb9af67, finding 4).
#
# THE WRITE re-renders, refuses (exit 78, naming both hashes, nothing
# done) unless today's plan hashes to the approved one, prints the plan
# (the capture before the act), and runs `talosctl -n <address> patch
# machineconfig --mode=no-reboot --patch=<the declaration>` through the
# ops_talosctl door (the talosconfig David placed in /etc/boss-ops).
# `patch machineconfig` is not conditional: Talos computes the delta
# against the config it holds at apply time, seconds after the re-render
# matched. With one writer (this verb, under a passkey) that window is
# accepted; a second writer in it would be applied over (review 9cb9af67,
# note 8).
#
# THE EFFECT IS READ BACK, and it is the NODE, not only its config: every
# BOSS_NODE_CONVERGE_POLL_S (default 5) up to BOSS_NODE_CONVERGE_WAIT_S
# (default 120, inside the verb's timeout), the live machine config
# through check-declared.sh against the declared blob — for a NARROWED
# patch, against the patch applied, every entry MATCH, AND against the
# whole declaration with every entry the patch did not carry reading
# exactly as it did before the apply, so a patch that disturbed an entry
# it never named is no effect — and then the Node:
# Ready=True, with its kubelet lease (kube-node-lease/<node>) renewed at
# least BOSS_NODE_CONVERGE_SETTLE_S (default 20) after the apply returned
# — a kubelet running after the restart the change causes, not a stale
# condition. The verdict is the read taken at the END of the bound, so a
# node back early is read again (a runtime can report NotReady a status
# update after the kubelet's first fresh lease; review be5ba8f7, finding
# 5): every successful run takes the whole bound. Only then is the line
# the verb file declares as `effect` printed; otherwise exit 1 saying the
# node is NOT proven, with what each read said (review 9cb9af67, finding
# 3). The check's exit 0 or 1 counts only beside its own summary line —
# a check that died printing nothing is not "no findings" (review
# be5ba8f7, finding 2).
#
# Exit 78 is a refusal (the request was wrong or no longer true); exit 1
# a step that failed, including a read that could not look — but an
# install disk nobody could read is a refusal, like a wrong one.
set -uo pipefail

ME=node-converge
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=infra/forge/cluster-node-lib.sh
. "$HERE/cluster-node-lib.sh"

PLAN=0
if [ "${1-}" = "--plan" ]; then
    PLAN=1
    shift
    [ $# -eq 2 ] || node_refuse "usage: node-converge.sh --plan <node> <tree-sha> — the plan takes the node and the commit whose declaration it applies, and nothing else"
else
    [ $# -eq 3 ] || node_refuse "usage: node-converge.sh <node> <tree-sha> <plan-sha256> — this applies only an APPROVED plan, and the hash is what the approval signed. Render one with --plan (the plan-a-node-converge verb)"
    [[ "$3" =~ ^[0-9a-f]{64}$ ]] || node_refuse "the plan hash must be 64 hex characters, got '$3'"
    APPROVED="$3"
fi
NODE="$1"
SHA="$2"
node_check_id "$NODE"
[[ "$SHA" =~ ^[0-9a-f]{40}$ ]] \
    || node_refuse "the tree sha must be one full 40-hex commit (never an abbreviation, a branch or HEAD — a name that moves is not what a passkey can sign), got '$SHA'"
command -v jq >/dev/null 2>&1 || node_fail "jq is not on PATH — the registry cannot be read, and no evidence is not a node"
command -v git >/dev/null 2>&1 || node_fail "git is not on PATH — the declaration is read out of git at the named commit, and there is no other source"

WAIT_S="${BOSS_NODE_CONVERGE_WAIT_S:-120}"
POLL_S="${BOSS_NODE_CONVERGE_POLL_S:-5}"
# The kubelet lease must be renewed this long after the apply returned:
# twice its ~10 s renew interval, so a renewal by the kubelet Talos is
# about to restart cannot pass for one by the kubelet that came back.
SETTLE_S="${BOSS_NODE_CONVERGE_SETTLE_S:-20}"
case "${WAIT_S:-empty}${POLL_S:-empty}${SETTLE_S:-empty}" in
    *[!0-9]*) node_fail "BOSS_NODE_CONVERGE_WAIT_S, _POLL_S and _SETTLE_S must be whole seconds, got '$WAIT_S', '$POLL_S' and '$SETTLE_S'" ;;
esac

WORK="$(mktemp -d)" || node_fail "cannot make a scratch directory"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/decl"

# The checkout the runner hands its verbs (BOSS_OPS_CHECKOUT: on the
# forge the runner executes root's tree, which has no .git, so the
# declaration's history is read in the checkout, as its owner — backlog
# a604a35b), else the tree this script runs from (ops-runner.sh's
# OPS_REPO_ROOT); BOSS_NODE_CONVERGE_TREE is the tests' seam.
TREE="${BOSS_NODE_CONVERGE_TREE:-${BOSS_OPS_CHECKOUT:-$(cd "$HERE/../.." && pwd)}}"
REL="infra/cluster/talos/patches/$NODE.yaml"
CHECK="$HERE/../cluster/talos/check-declared.sh"
[ -r "$CHECK" ] || node_fail "the read-back $CHECK is not in this checkout — an effect nobody can read is not applied"

# mask — talosctl's and the check's words, with anything shaped like a
# credential withheld: a long run of token characters, and the live line
# a parse error quotes (check-declared's "got '…'").
mask() {
    sed -E 's#[A-Za-z0-9+/=_-]{40,}#<withheld: a token-shaped run>#g; s#(, got ).*#\1<withheld: a line of the live config>#'
}

# CREDENTIAL_SHAPES — the awk functions every reader of a changed line of
# Talos's diff judges it with, prepended to render_diff's program and to
# reboot_entries'. ONE definition, because two drifted: reboot_entries
# withheld a line by its key alone and left the value to mask, whose
# floor is 40 characters, so a 37-character secret in a files entry's
# content body printed in a REFUSED message that render_diff would have
# withheld (backlog 34354fdb, review 2471602a).
#
# credential_key(k) — k (any case) is a credential-shaped key.
# credential_value(s) — s carries a value shaped like a credential,
# whatever key it sits under (review 9cb9af67, finding 5): a PEM header; a
# URL's userinfo (scheme://user:password@); a base64 run of 16 or more
# characters carrying upper case, lower case and a digit, slash and plus
# included; whole base64 quads ending in = or == (padding), of any
# length; a hex run of 16 or more carrying a digit and a letter; a run of
# token characters [A-Za-z0-9_-] (base64url) of 16 or more carrying upper
# case, lower case and a digit, or of 32 or more of any case; a JWT
# segment; and a bootstrap token (6.16 lowercase alphanumerics). The
# floors were 40 for base64 and 32 for hex until review 504ecbe6 measured
# standard base64 at 36, 32 and 24 characters, hex at 24 and 31, a URL's
# password and a PEM body's short last line printing in a REFUSED
# message; base64url kept the 32 floor until review 60dc7b7c measured a
# 22-character secrets.token_urlsafe(16) value with a - and a
# 27-character one with an _ printing, because a - or _ split them before
# the mixed-case rule saw them whole. The changed lines come only from a
# five-class patch, whose values are short words, numbers and paths (no
# declared value today has upper case, lower case and a digit in one run,
# or ends in =), so these cost nothing legitimate; render_diff refuses on
# them, which is the closed side to fail on.
CREDENTIAL_SHAPES='
    function credential_key(k) {
        k = tolower(k)
        return k == "ca" || k == "crt" || k == "secret" || k ~ /key$/ \
            || k ~ /token|secret|password|passphrase|privatekey|private_key|certificate|encryptionkey|aescbc|secretbox|bootstrap/
    }
    function credential_value(s,   r, t, b, i) {
        if (s ~ /BEGIN [A-Z ]*(PRIVATE KEY|CERTIFICATE)/) return 1
        if (s ~ /:\/\/[^\/@ :]+:[^\/@ ]+@/) return 1
        t = s
        while (match(t, /[A-Za-z0-9+\/=]+/)) {
            r = substr(t, RSTART, RLENGTH)
            t = substr(t, RSTART + RLENGTH)
            if (length(r) >= 16 && r ~ /[A-Z]/ && r ~ /[a-z]/ && r ~ /[0-9]/) return 1
            if (length(r) >= 4 && length(r) % 4 == 0 && r ~ /^[A-Za-z0-9+\/]+==?$/) return 1
        }
        t = s
        while (match(t, /[0-9A-Fa-f]+/)) {
            r = substr(t, RSTART, RLENGTH)
            t = substr(t, RSTART + RLENGTH)
            if (length(r) >= 16 && r ~ /[0-9]/ && r ~ /[A-Fa-f]/) return 1
        }
        t = s
        while (match(t, /[A-Za-z0-9_-]+/)) {
            r = substr(t, RSTART, RLENGTH)
            t = substr(t, RSTART + RLENGTH)
            if (length(r) >= 32 || (length(r) >= 16 && r ~ /[A-Z]/ && r ~ /[a-z]/ && r ~ /[0-9]/)) return 1
        }
        if (s ~ /eyJ[A-Za-z0-9_-]*\./) return 1
        # No interval expressions: mawk (Debian awk) does not read them.
        b = "[a-z0-9][a-z0-9][a-z0-9][a-z0-9][a-z0-9][a-z0-9]\\."
        for (i = 0; i < 16; i++) b = b "[a-z0-9]"
        return s ~ b
    }
'

# --- the registry first: a node with no Talos role is refused before any
# --- door opens --------------------------------------------------------------
node_read_registry "$NODE"
node_require_talos "$NODE"

# --- the declaration, out of git at the named commit -------------------------
# The runner executes verbs AS ROOT and the checkout is its owner's; since
# git 2.35.2 a repository owned by somebody else is "dubious ownership"
# and every command refuses (delete-orphan-object.sh measured it,
# ops-request c9877f75). So every git read drops to the owner, read off
# the directory — never safe.directory, which would make a root write
# into a user's clone reachable by the next edit.
[ -d "$TREE" ] || node_fail "the checkout $TREE does not exist, so there is no declaration to read"
OWNER_UID="$(stat -c %u "$TREE" 2>/dev/null)"
OWNER="$(stat -c %U "$TREE" 2>/dev/null)"
if [ "$(id -u)" != "$OWNER_UID" ]; then
    { [ -n "$OWNER" ] && [ "$OWNER" != UNKNOWN ] && id -u "$OWNER" >/dev/null 2>&1; } \
        || node_fail "cannot resolve the owner of $TREE (stat says '${OWNER:-}', uid ${OWNER_UID:-?}) — there is no account to read its git as"
    OWNER_HOME="$(getent passwd "$OWNER" | cut -d: -f6)"
fi
g() {
    if [ "$(id -u)" = "$OWNER_UID" ]; then
        git -C "$TREE" "$@"
    else
        runuser -u "$OWNER" -- env HOME="${OWNER_HOME:-/}" PATH="$PATH" git -C "$TREE" "$@"
    fi
}
g cat-file -e "$SHA^{commit}" 2> "$WORK/git.err" \
    || node_refuse "commit $SHA is not in the checkout $TREE — name a commit on the main this host converged to"
# An annotated tag's object id peels to its commit and would pass the
# line above, then print as "commit <tag id>" in the signed plan (review
# 9cb9af67, note 9): the name signed must BE the commit.
[ "$(g rev-parse --verify --quiet "$SHA^{commit}" 2>/dev/null)" = "$SHA" ] \
    || node_refuse "$SHA is not itself a commit (an annotated tag's id peels to one) — name the commit"
g merge-base --is-ancestor "$SHA" HEAD 2> "$WORK/git.err"
case $? in
    0) ;;
    1) node_refuse "commit $SHA is not on the history this checkout converged to (HEAD $(g rev-parse --short HEAD 2>/dev/null)) — a declaration applies only once it has landed and this host has it" ;;
    *) node_fail "git could not say whether $SHA is on the converged history: $(tr '\n' ' ' < "$WORK/git.err")" ;;
esac
BLOB="$(g rev-parse --verify --quiet "$SHA:$REL" 2>/dev/null)" \
    || node_refuse "commit $SHA declares nothing for $NODE: there is no $REL in its tree"
HEAD_BLOB="$(g rev-parse --verify --quiet "HEAD:$REL" 2>/dev/null)" \
    || node_refuse "this checkout's HEAD declares nothing for $NODE (no $REL), so the declaration at $SHA is not the current one"
[ "$BLOB" = "$HEAD_BLOB" ] \
    || node_refuse "the declaration at $SHA ($REL, blob $BLOB) is not the one HEAD $(g rev-parse HEAD 2>/dev/null) carries (blob $HEAD_BLOB) — it changed since, and applying the older one would regress $NODE. Name the commit that carries the current declaration"
[ "$(g cat-file -t "$BLOB" 2>/dev/null)" = blob ] || node_refuse "$REL at $SHA is not a file"
g cat-file blob "$BLOB" > "$WORK/decl/$NODE.yaml" 2> "$WORK/git.err" \
    || node_fail "could not read $REL at $SHA: $(tr '\n' ' ' < "$WORK/git.err")"
[ -s "$WORK/decl/$NODE.yaml" ] || node_refuse "$REL at $SHA is empty — there is nothing to converge"
# talosctl reads a --patch value that begins with @ as a PATH inside its
# container, which is exactly the free path this verb never takes.
[ "$(head -c 1 "$WORK/decl/$NODE.yaml")" != "@" ] || node_refuse "$REL at $SHA begins with @, which talosctl would read as a file path, not a patch"
PATCH="$(cat "$WORK/decl/$NODE.yaml")"

# check_declared <args…> — check-declared.sh against the declared blob,
# run FROM the scratch directory with a relative path: the check prints
# the declaration's path, and a mktemp name in the signed bytes would
# make every render of one true state a different plan.
check_declared() { check_declared_in decl "$@"; }
# check_declared_in <dir> <args…> — the same, against the declaration in
# $WORK/<dir>: `decl` the declared blob, `narrow` the narrowed patch. The
# narrowed patch is read as one (--narrowed, backlog a93010a1): when every
# machine entry is live and only a user volume is ABSENT, the patch is the
# UserVolumeConfig document alone, which a DECLARATION may never be —
# live, ops-request 797b0d0d refused its own patch on exactly that, and
# David applied the volume by hand.
check_declared_in() {
    local dir="$1"
    shift
    [ "$dir" = narrow ] && set -- --narrowed "$@"
    (cd "$WORK" && BOSS_TALOS_PATCHES="$dir" bash "$CHECK" "$@")
}

# patch_documents <file> — the documents a patch in canonical form carries,
# one phrase: "the machine fragment" and "<kind> <name>" for each other
# document, with "(no machine fragment)" when it has none. Canonical form
# (just proven by the check) puts every document's keys at column 0.
patch_documents() {
    awk '
        function flush() {
            if (!seen) return
            if (mach) out = out (out ? ", " : "") "the machine fragment"
            else out = out (out ? ", " : "") kind " " name
            seen = 0; mach = 0; kind = "a kind-less document"; name = ""; any++
        }
        BEGIN { kind = "a kind-less document" }
        /^---$/ { flush(); next }
        /^[ ]*#/ || /^[ ]*$/ { next }
        { seen = 1 }
        /^machine:/ { mach = 1; hadmach = 1 }
        /^kind: / { kind = substr($0, 7) }
        /^name: / { name = substr($0, 7) }
        END { flush(); print out (hadmach ? "" : " (no machine fragment)") }' "$1"
}

# Every declared entry must be one the read-back can read. The same checks
# print the install model the declaration names, if it names one.
check_declared --install-model "$NODE" > "$WORK/classes.out" 2> "$WORK/classes.err"
case $? in
    0) ;;
    3 | 2) node_refuse "$REL at $SHA declares what check-declared.sh cannot read back, so its effect could not be proven and nothing is applied: $(cat "$WORK/classes.out" "$WORK/classes.err" | tr '\n' ' ')" ;;
    *) node_fail "check-declared.sh could not judge the declaration: $(cat "$WORK/classes.out" "$WORK/classes.err" | tr '\n' ' ')" ;;
esac
INSTALL_MODEL="$(cat "$WORK/classes.out")"

# --- the doors, and the cluster's agreement ----------------------------------
node_door
T="$(ops_talosctl)"
node_agree_cluster "$NODE"

# read_back <tag> [dir] — the live machine config, piped straight into the
# check against the declared blob (or the narrowed patch, dir `narrow`)
# and never written down: sets GET_RC and CHECK_RC, the findings in
# $WORK/<tag>.out.
read_back() {
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    $T -n "$NODE_ADDRESS" get machineconfig -o yaml < /dev/null 2> "$WORK/$1.get" \
        | check_declared_in "${2:-decl}" "$NODE" > "$WORK/$1.out" 2> "$WORK/$1.err"
    local st=("${PIPESTATUS[@]}")
    GET_RC="${st[0]}"
    CHECK_RC="${st[1]}"
}

# observe_install_disk — the model the declaration names must be the one
# disk Talos is installed on (backlog 665d807b): read the system disk's
# identity and the whole disk inventory, and let install-disk-observation.py
# judge them. Sets INSTALL_DISK, its bounded {"disk_id", "model"} line, or
# empty when the declaration names no install disk. Refuses, before any dry
# run, on a model that is another disk's or more than one disk's and on an
# observation nobody could read: the next install or upgrade WIPES the disk
# the selector names.
observe_install_disk() {
    local what
    INSTALL_DISK=""
    [ -n "$INSTALL_MODEL" ] || return 0
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    { what=systemdisk && $T -n "$NODE_ADDRESS" get systemdisk -o json < /dev/null > "$WORK/systemdisk.json" 2> "$WORK/disk-read.err"; } \
        && { what=disks && $T -n "$NODE_ADDRESS" get disks -o json < /dev/null > "$WORK/disks.json" 2> "$WORK/disk-read.err"; } \
        || node_refuse "could not read $what on $NODE ($NODE_ADDRESS) to compare its installed disk with the declared install model '$INSTALL_MODEL' ($(mask < "$WORK/disk-read.err" | tr '\n' ' ')) — nothing was applied"
    INSTALL_DISK="$(python3 "$HERE/install-disk-observation.py" "$NODE_ADDRESS" "$INSTALL_MODEL" "$WORK/systemdisk.json" "$WORK/disks.json" 2> "$WORK/disk-observation.err")" \
        && [ -n "$INSTALL_DISK" ] \
        || node_refuse "the install disk $REL declares for $NODE ('$INSTALL_MODEL') is not proven to be the one Talos is installed on: $(mask < "$WORK/disk-observation.err" | tr '\n' ' ')— nothing was applied"
}

# MODE — the one apply mode this run's dry runs and apply take: no-reboot,
# or staged once stage() has judged a narrowed patch Talos refuses live
# (backlog 61934727). Each is spelled as a literal where it is passed, so
# the bounded-verbs lint reads every mode this script can hand talosctl.
MODE=no-reboot
STAGED=0
mode_flag() {
    if [ "$MODE" = staged ]; then echo --mode=staged; else echo --mode=no-reboot; fi
}

# dry <n> — a dry run with the patch applied <n> times, in MODE;
# talosctl's words in $WORK/dry<n>.all (stdout, then stderr, where
# talosctl prints the mode details and the diff), its status in DRY_RC.
dry() {
    local args=() i
    for ((i = 0; i < $1; i++)); do args+=("--patch=$PATCH"); done
    # shellcheck disable=SC2086
    $T -n "$NODE_ADDRESS" patch machineconfig "$(mode_flag)" --dry-run "${args[@]}" \
        < /dev/null > "$WORK/dry$1.out" 2> "$WORK/dry$1.err"
    DRY_RC=$?
    cat "$WORK/dry$1.out" "$WORK/dry$1.err" > "$WORK/dry$1.all"
}

# no_reboot_refusal <file> — true only when talosctl's words are Talos's
# own refusal of a change it cannot apply live: an InvalidArgument or
# FailedPrecondition status saying "without (a) reboot", or "this config
# change can't be applied in immediate mode" — immediate mode is Talos's
# own name for --mode=no-reboot, and those are the words it answered with
# on 2026-10-19 (ops-request fa6fd412), which this matcher did not know,
# so a real refusal read as a dry run that "did not answer" and exited 1
# (backlog 164d6ffe). Anything else that happens to mention a reboot — a
# timeout while a node reboots, a proxy's "rebooting" — is not that
# refusal, and says nothing about what was applied (review 9cb9af67,
# finding 7).
NO_REBOOT_ERE="code = (InvalidArgument|FailedPrecondition).*(without (a )?reboot|can't be applied in immediate mode)"
no_reboot_refusal() {
    grep -Eq "$NO_REBOOT_ERE" "$1"
}

# talos_words <file> — talosctl's words through the line that is Talos's
# refusal (NO_REBOOT_ERE, the one no_reboot_refusal matched), masked, on
# one line, and never past "diff:" wherever on a line it stands. The
# diff's context lines are live config nobody asked to see; its changed
# lines are named by reboot_entries. Until review 504ecbe6 this stopped
# only at a line STARTING with "diff:", so a diff opening mid-line
# ("…immediate mode diff: --- a") was quoted whole through mask alone,
# live context and a 37-character secret included: an unknown shape now
# prints less, never more. talosctl's own "patched MachineConfigs… at
# the node" progress line is left out: beside a refusal that applied
# nothing it says the opposite of the verdict (review 2471602a).
talos_words() {
    awk -v re="$NO_REBOOT_ERE" '
        /^[[:space:]]*patched MachineConfigs/ { next }
        { i = index($0, "diff:"); if (i) { print substr($0, 1, i - 1); exit } }
        { print }
        $0 ~ re { exit }' "$1" | mask | tr '\n' ' ' | sed 's/ *$//'
}

# reboot_entries <file> — the entries Talos would not apply live: the
# changed lines of the diff it attaches after "diff:" to an immediate-mode
# refusal, indentation folded, masked, joined by "; ". A line whose key or
# value is credential-shaped is withheld by the same CREDENTIAL_SHAPES
# render_diff judges with, and so is every line UNDER one (review
# 504ecbe6): the lines after a credential key indented deeper than it (a
# block scalar's body — yaml.v3, which Talos marshals with, writes any
# string ending in a newline that way — or a nested mapping), whether the
# key's line changed or is context, and a PEM block from its BEGIN line to
# its END line or the first line indented less. A line naming a
# credential in any other key form is withheld too (credential_word).
# Empty when Talos attached no diff (its "without a reboot" wording
# carries none) — and when Talos stops opening its diff at the start of a
# line with "diff:", which leaves the verdict REFUSED and only the entries
# unnamed, since talos_words stops at "diff:" wherever it stands.
reboot_entries() {
    awk "$CREDENTIAL_SHAPES"'
        # credential_word(s) — s names a credential anywhere, in a key form
        # credential_key never sees: TOML, JSON, an env line, an HTTP
        # header, a registry auth (review 504ecbe6). Here only: this reader
        # withholds, so a false match costs one line of a message, while
        # render_diff REFUSES on its judges.
        function credential_word(s) {
            s = tolower(s)
            return s ~ /passw|passphrase|secret|token|bearer|authoriz|private|credential/ \
                || s ~ /(^|[^a-z])auth([^a-z]|$)/
        }
        !d && /^[[:space:]]*diff:/ { d = 1; next }
        !d { next }
        /^(\+\+\+|---|@@) / { hold = 0; next }
        !/^[+ -]/ { next }
        {
            v = substr($0, 2)
            blank = (v !~ /[^[:space:]]/)
            match(v, /^[[:space:]]*/)
            ind = RLENGTH
            if (hold && !blank && ind < holdmin) hold = 0
            gsub(/^[[:space:]]+|[[:space:]]+$/, "", v)
            gsub(/[[:space:]]+/, " ", v)
            k = v
            sub(/^- /, "", k)
            if (k ~ /^[A-Za-z0-9_.\/-]+:( |$)/) sub(/:.*$/, "", k); else k = ""
            if (hold) {
                v = "<withheld: a line under a credential>"
                if (pem && $0 ~ /-----END /) hold = 0
            } else if (credential_key(k)) {
                v = "<withheld: a credential-shaped key>"
                hold = 1; pem = 0; holdmin = ind + 1
            } else if (credential_value(v)) {
                if (v ~ /BEGIN [A-Z ]*(PRIVATE KEY|CERTIFICATE)/) { hold = 1; pem = 1; holdmin = ind }
                v = "<withheld: a credential-shaped value>"
            } else if (credential_word(v)) {
                v = "<withheld: a line naming a credential>"
            }
            if (substr($0, 1, 1) != " ") print substr($0, 1, 1) " " v
        }' "$1" | mask | tr '\n' ';' | sed 's/;/; /g; s/; $//'
}

# judge_dry <n> — refuse a dry run that needs a reboot or says anything
# but "without a reboot", fail one that did not answer; then split it into
# $WORK/dry<n>.summary and $WORK/dry<n>.diff.
judge_dry() {
    if [ "$DRY_RC" -ne 0 ]; then
        if no_reboot_refusal "$WORK/dry$1.all"; then
            local unapplied
            unapplied="$(reboot_entries "$WORK/dry$1.all")"
            node_refuse "the declaration would need a REBOOT of $NODE: Talos, asked in --mode=no-reboot, refused it ($(talos_words "$WORK/dry$1.all")) — ${unapplied:+the change it would not apply live: $unapplied. }A reboot is never this verb — nothing was applied"
        fi
        node_fail "talosctl -n $NODE_ADDRESS patch machineconfig --dry-run did not answer ($(mask < "$WORK/dry$1.all" | tr '\n' ' ')) — a dry run applies nothing"
    fi
    # talosctl may open its response with the node it answered for (its
    # PrintApplyResults does when the response carries a hostname): `<the
    # registry's address>: ` or `<node>: `, on the summary's first line.
    # Only those two prefixes are read; any other stays unparsed and fails
    # closed (review 9cb9af67, finding 6).
    awk -v sumf="$WORK/dry$1.summary" -v addr="$NODE_ADDRESS" -v name="$NODE" '
        s == 0 {
            v = $0
            if (index(v, addr ": ") == 1) v = substr(v, length(addr) + 3)
            else if (index(v, name ": ") == 1) v = substr(v, length(name) + 3)
            if (v ~ /^[[:space:]]*Dry run summary:[[:space:]]*$/) s = 1
            next
        }
        s == 1 && NF { v = $0; sub(/^[[:space:]]+/, "", v); sub(/[[:space:]]+$/, "", v); print v > sumf; s = 2; next }
        s == 2 && /^[[:space:]]*Config diff:[[:space:]]*$/ { s = 3; next }
        s == 3 { print }
        END { if (s != 3) exit 5 }' "$WORK/dry$1.all" > "$WORK/dry$1.diff"
    [ $? -eq 0 ] || node_fail "Talos's dry run did not read as a summary and a config diff, so whether $NODE would reboot is unknown — no evidence is not a pass, and nothing was applied (it printed $(wc -l < "$WORK/dry$1.all" | tr -d ' ') line(s), not rendered)"
    local summary
    summary="$(cat "$WORK/dry$1.summary")"
    if [ "$MODE" = staged ]; then
        # Talos v1.13.8's own words for --mode=staged
        # (v1alpha1_server.go, ApplyConfiguration).
        case "$summary" in
            "Staged configuration to be applied after the next reboot (skipped in dry-run)." | "Staged configuration to be applied after the next reboot (skipped in dry-run)") ;;
            *) node_refuse "Talos's staged dry run for $NODE says '$summary', not 'Staged configuration to be applied after the next reboot' — nothing was applied" ;;
        esac
        return
    fi
    case "$summary" in
        "Applied configuration without a reboot (skipped in dry-run)." | "Applied configuration without a reboot (skipped in dry-run)") ;;
        *) node_refuse "Talos's dry run for $NODE says '$summary', not 'Applied configuration without a reboot' — only a change Talos applies live is this verb. Nothing was applied" ;;
    esac
}

# render_diff — Talos's raw diff ($WORK/dry1.diff) as the plan shows it:
# headers and changed lines as they are, every context line reduced to its
# key. Refuses a changed line shaped like a credential (CREDENTIAL_SHAPES),
# naming the line and the key. Sets PLUS and MINUS.
render_diff() {
    awk -v cntf="$WORK/diff.counts" -v whyf="$WORK/diff.why" "$CREDENTIAL_SHAPES"'
        # split a YAML line body into IND (indent), DASH ("- " or "") and
        # REST; KEY is the mapping key REST opens with, or "".
        function parse(body) {
            match(body, /^ */)
            IND = substr(body, 1, RLENGTH)
            REST = substr(body, RLENGTH + 1)
            DASH = ""
            if (REST ~ /^- /) { DASH = "- "; REST = substr(REST, 3) }
            KEY = ""
            if (REST ~ /^[A-Za-z0-9_.\/-]+:$/ || REST ~ /^[A-Za-z0-9_.\/-]+: /) {
                KEY = REST
                sub(/:.*$/, "", KEY)
            }
        }
        function secret(why) { print why > whyf; bad = 1 }
        BEGIN {
            plus = 0; minus = 0; bad = 0; odd = 0; hunk = 0
        }
        /^[[:space:]]*$/ { next }
        hunk == 0 && (/^--- / || /^\+\+\+ /) { print; next }
        /^@@ / { hunk = 1; print; next }
        /^No changes/ { next }
        /^[+-]/ {
            body = substr($0, 2)
            if (substr($0, 1, 1) == "+") plus++; else minus++
            parse(body)
            if (credential_key(KEY)) {
                secret("line " NR " of Talos\047s diff changes the value of \047" KEY "\047, a credential-shaped key")
                next
            }
            if (credential_value(body)) {
                secret("line " NR " of Talos\047s diff carries a credential-shaped value (a PEM header, a URL password, a mixed-case base64 or base64url run of 16 or more, base64 padding, a hex run of 16 or more, a token run of 32 or more, a JWT or a bootstrap token)")
                next
            }
            print
            next
        }
        /^ / {
            parse(substr($0, 2))
            if (KEY != "") {
                v = substr(REST, length(KEY) + 2)
                print " " IND DASH KEY ":" (v ~ /[^ ]/ ? " …" : "")
            } else if (REST == "") {
                print " " IND DASH
            } else {
                print " " IND DASH "…"
            }
            next
        }
        { odd++ }
        END {
            printf "%d %d %d\n", plus, minus, odd > cntf
            if (bad) exit 3
            if (odd) exit 4
        }' "$WORK/dry1.diff" > "$WORK/diff.rendered"
    case $? in
        0) ;;
        3) node_refuse "Talos's diff for $NODE touches a credential, so it is not rendered and nothing is applied: $(tr '\n' ' ' < "$WORK/diff.why")— a declaration here holds non-secret entries only (README.md beside the patches)" ;;
        4) node_fail "Talos's diff for $NODE held $(cut -d' ' -f3 "$WORK/diff.counts") line(s) that are not a unified diff, so it cannot be rendered safely; nothing was applied" ;;
        *) node_fail "the diff could not be rendered; nothing was applied" ;;
    esac
    read -r PLUS MINUS _ < "$WORK/diff.counts"
}

# findings <file> — check-declared.sh's findings as the plan and the
# failure line show them: each verdict with its key, never the values it
# printed beside them. The check prints live values — an UNDECLARED
# /var/local file's whole content, both sides of a DRIFT — and a signed
# plan lands on the packet's approve step, so they stay here (review
# 9cb9af67, finding 4). Its header and summary lines carry counts only.
findings() {
    awk '
        /^(MATCH|DRIFT|ABSENT|DOUBLED|UNDECLARED) / { printf "%-10s %s\n", $1, $2; next }
        /^read / || /^check-declared: / || /^UNVERIFIED / { print; next }
        { n++ }
        END { if (n) printf "(%d other line(s) of the check withheld)\n", n }' "$1" | mask
}

# has_summary <file> — the check's closing line for THIS node is there:
# `check-declared: <node>: <n> match, …`. Its absence means the check
# did not finish a comparison, whatever its exit code.
has_summary() {
    grep -Eq "^check-declared: $NODE: [0-9]+ match, " "$1"
}

# entries <n> — "<n> entry" or "<n> entries".
entries() { [ "$1" -eq 1 ] && echo "1 entry" || echo "$1 entries"; }

# --- the staged patch (backlog 61934727) ---------------------------------------
# read_stored <tag> [dir] — read_back's twin for the config Talos STORES
# for the next boot (the MachineConfig resource `persistent`, which a
# staged apply writes and the running `v1alpha1` does not follow until a
# reboot): piped straight into the check, never written down.
read_stored() {
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    $T -n "$NODE_ADDRESS" get machineconfig persistent -o yaml < /dev/null 2> "$WORK/$1.get" \
        | check_declared_in "${2:-decl}" "$NODE" > "$WORK/$1.out" 2> "$WORK/$1.err"
    local st=("${PIPESTATUS[@]}")
    GET_RC="${st[0]}"
    CHECK_RC="${st[1]}"
}

# spec_sum <id> — sha256 of the MachineConfig resource <id>'s spec (the
# config itself, below its metadata, which carries the resource's own id
# and version), piped straight from talosctl: the config is never written
# down and only its hash leaves the pipe. Sets SPEC_SUM; fails the run
# (here, never inside a command substitution, whose exit is its own) when
# it cannot read.
#
# spec_sum <id> <sum if absent> — the same, except that Talos's own
# NotFound for resource <id> sets SPEC_SUM to <sum if absent>. Only for
# `persistent` (backlog e956d303, ops-request 200c89b8: w-4 has none).
# Measured in Talos v1.13.8 source: machined creates the MachineConfig
# `persistent` only when it stores a config for the next boot
# (v1alpha2_state.go:305-311) — an apply in --mode=no-reboot, staged or
# reboot (v1alpha1_server.go:308-325), or a boot whose config did not
# come from STATE alone (acquire.go:220-229) — and keeps it in memory.
# So its NotFound means nothing was stored since this boot: the next boot
# loads the config this one runs, and nothing is staged. Every other
# failure (another code, another resource, another status) is unreadable
# and fails as before: never read as nothing staged.
spec_sum() {
    local out st
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    out="$($T -n "$NODE_ADDRESS" get machineconfig "$1" -o yaml < /dev/null 2> "$WORK/spec-$1.get" \
        | awk 'f; /^spec:/ { f = 1 } END { if (!f) exit 5 }' | sha256sum | cut -d' ' -f1; echo "${PIPESTATUS[*]}")"
    SPEC_SUM="${out%%$'\n'*}"
    st="${out##*$'\n'}"
    [ "$st" = "0 0 0 0" ] && return 0
    if [ -n "${2:-}" ] && [ "$st" = "1 5 0 0" ] \
        && grep -qF "rpc error: code = NotFound desc = resource MachineConfigs.config.talos.dev(config/$1@" "$WORK/spec-$1.get"; then
        SPEC_SUM="$2"
        return 0
    fi
    node_fail "could not read $NODE's machine config $1 to compare it with the config stored for its next boot (statuses $st: $(mask < "$WORK/spec-$1.get" | tr '\n' ' ')) — nothing was applied"
}

# stage — Talos refused the narrowed patch's no-reboot dry run in its own
# immediate-mode words ($WORK/dry1.all). Keep its words and the entries it
# would not apply live for the plan, refuse when the stored config already
# differs from the running one, and take the first dry run again STAGED.
# Sets MODE=staged, STAGED=1, STAGE_WORDS and STAGE_ENTRIES.
stage() {
    STAGE_WORDS="$(talos_words "$WORK/dry1.all")"
    STAGE_ENTRIES="$(reboot_entries "$WORK/dry1.all")"
    local running said
    spec_sum v1alpha1
    running="$SPEC_SUM"
    spec_sum persistent "$running"
    if [ "$running" != "$SPEC_SUM" ]; then
        # Prove the same scoped effect as the post-apply read-back. A
        # stored patch can match while entries it did not carry drift.
        if ! said="$(check_staged_patch)"; then
            node_refuse "the config stored for $NODE's next boot differs from the running one, and the narrowed patch is not proven staged: $said. Nothing was applied"
        fi
        node_refuse "the narrowed patch for $NODE is already staged: every patched entry is stored as MATCH, every other declared entry is stored as it runs, and the running config still reads as before. Nothing was applied. Live read-back remains deferred until after a separately approved reboot-node $NODE"
    fi
    MODE=staged
    STAGED=1
    dry 1
}

# --- the narrowed patch (backlog 9cf1673d, built for 67e98635) ------------------
# Part of the declaration is live, and Talos's merge appends list entries
# it cannot key, so the whole of it is neither dry-run nor applied (backlog
# a3b1084f: Talos refuses that dry run outright when the appended copy is
# not a no-reboot change). narrow <present> — PATCH becomes the declaration
# narrowed to its entries ABSENT live, as check-declared.sh --absent
# re-emits them from the DECLARED values in canonical form (a third read
# of the node; no live value reaches it), and both dry runs are taken
# again on it. Sets NARROWED=1, $WORK/applied.keys (the entries it
# carries, one per line), IDEM and NARROW_WHY. <present> names the live
# entries, for the plan.
NARROWED=0
narrow() {
    local present="$1" drift st n
    # A DRIFT is a live entry with another value. Adding entries cannot
    # correct it, and a patch narrowed past it would read back as
    # converged with the drift still there.
    drift="$(grep -E '^DRIFT ' "$WORK/before.out" | awk '{ print $1 " " $2 }' | mask | tr '\n' ';')"
    [ -z "$drift" ] \
        || node_refuse "part of the declaration is live on $NODE, so only its entries ABSENT live could be applied (Talos's merge appends list entries it cannot key) — and a declared entry DRIFTs live: ${drift%;}. Adding entries cannot correct a drift, and applying only the entries ABSENT live would leave it drifted while the read-back called $NODE converged. Keep every live entry: they are working config. Nothing was applied"
    mkdir -p "$WORK/narrow"
    # shellcheck disable=SC2086 # T is one line the door prints to be word-split
    $T -n "$NODE_ADDRESS" get machineconfig -o yaml < /dev/null 2> "$WORK/narrow.get" \
        | check_declared --absent "$NODE" > "$WORK/narrow/$NODE.yaml" 2> "$WORK/narrow.err"
    st=("${PIPESTATUS[@]}")
    [ "${st[0]}" -eq 0 ] \
        || node_fail "could not read $NODE's machine config to narrow the declaration ($(mask < "$WORK/narrow.get" | tr '\n' ' ')) — nothing was applied"
    case "${st[1]}" in
        0) ;;
        4) node_refuse "every entry the declaration at $SHA declares is already live on $NODE: ${present%;} — there is nothing to converge, and applying it could only add a second copy of a list entry Talos's merge cannot key. Keep every live entry: they are working config, and deleting one to unblock this breaks the node (a DOUBLED entry is left as found). Nothing was applied" ;;
        *) node_fail "check-declared.sh could not narrow $REL to the entries ABSENT live on $NODE (exit ${st[1]}): $(mask < "$WORK/narrow.err" | tr '\n' ' ') — nothing was applied" ;;
    esac
    # The narrowed patch is a declaration of its own, judged as one.
    check_declared_in narrow --only-read-classes "$NODE" > "$WORK/narrow-classes.out" 2>&1 \
        || node_refuse "the narrowed patch for $NODE is not one a converge may apply: $(tr '\n' ' ' < "$WORK/narrow-classes.out") — nothing was applied"
    # Its entries are exactly the ones the first read found ABSENT, and a
    # read of the node against it finds every one of them ABSENT.
    grep -E '^ABSENT ' "$WORK/before.out" | awk '{ print $2 }' > "$WORK/applied.keys"
    read_back narrow-before narrow
    { [ "$GET_RC" -eq 0 ] && [ "$CHECK_RC" -le 1 ] && has_summary "$WORK/narrow-before.out"; } \
        || node_fail "could not read $NODE against the narrowed patch (check-declared.sh exit $CHECK_RC): $(mask < "$WORK/narrow-before.err" | tr '\n' ' ') — nothing was applied"
    grep -E '^(MATCH|DRIFT|ABSENT|DOUBLED) ' "$WORK/narrow-before.out" \
        | awk '{ print ($1 == "ABSENT" ? "" : $1 " ") $2 }' > "$WORK/narrow.keys"
    cmp -s "$WORK/applied.keys" "$WORK/narrow.keys" \
        || node_fail "$NODE moved between two reads: the narrowed patch's entries are not the ones the plan found ABSENT ($(mask < "$WORK/narrow.keys" | tr '\n' ' ')) — nothing was applied; render the plan again"
    n="$(wc -l < "$WORK/applied.keys" | tr -d ' ')"
    NARROWED=1
    PATCH="$(cat "$WORK/narrow/$NODE.yaml")"
    NARROW_WHY="narrowed: these declared entries are already live: ${present%;} — and Talos's merge appends list entries it cannot key, so the whole declaration is neither dry-run nor applied; the patch applied is the declaration narrowed to the $(entries "$n") ABSENT live, and every live entry is kept as found"

    dry 1
    if [ "$DRY_RC" -ne 0 ] && no_reboot_refusal "$WORK/dry1.all"; then
        stage
    fi
    judge_dry 1
    render_diff
    [ $((PLUS + MINUS)) -gt 0 ] \
        || node_refuse "Talos's dry run of the narrowed patch changes nothing on $NODE, so there is nothing to converge"
    # A staged change is read back live only after a reboot, so what is
    # signed must be exactly what is added: no line of the running config
    # removed or rewritten.
    [ "$STAGED" -eq 0 ] || [ "$MINUS" -eq 0 ] \
        || node_refuse "Talos's staged dry run of the narrowed patch for $NODE removes or rewrites $MINUS line(s) of its config — a staged patch is additions only, because nothing reads it live until the node reboots. Nothing was applied"
    dry 2
    judge_dry 2
    if cmp -s "$WORK/dry1.summary" "$WORK/dry2.summary" && cmp -s "$WORK/dry1.diff" "$WORK/dry2.diff"; then
        IDEM="idempotent: yes — Talos's dry run of the narrowed patch applied twice is the dry run of it applied once"
    else
        IDEM="idempotent: no — applied twice the narrowed patch would append again; every entry it applies reads ABSENT live, so this run adds each once"
    fi
}

# moved_entries — the declared entries the narrowed patch did NOT carry
# whose line in the check changed between the read before the apply and
# $WORK/after.out: their keys, masked, one line. The lines compared are
# the check's own (DRIFT and UNDECLARED carry live values) and stay here;
# only the keys are said.
# moved_entries [tag] — the same against $WORK/<tag>.out (default after;
# the staged read-back names the stored config's read).
moved_entries() {
    local f to="${1:-after}"
    for f in before "$to"; do
        awk 'NR == FNR { skip[$0] = 1; next }
             /^(MATCH|DRIFT|ABSENT|DOUBLED|UNDECLARED) / && !($2 in skip)' \
            "$WORK/applied.keys" "$WORK/$f.out" | LC_ALL=C sort > "$WORK/$f.kept" || return 1
    done
    LC_ALL=C comm -3 "$WORK/before.kept" "$WORK/$to.kept" | awk '{ print $2 }' | LC_ALL=C sort -u | mask | tr '\n' ' '
}

# verdicts <tag> — every verdict and key of $WORK/<tag>.out, sorted: the
# staged read-back holds the running config's to the read before the apply.
verdicts() {
    grep -E '^(MATCH|DRIFT|ABSENT|DOUBLED|UNDECLARED) ' "$WORK/$1.out" | awk '{ print $1 " " $2 }' | LC_ALL=C sort
}

# check_staged_patch — prove the scoped stored and running read-back, or
# print a bounded reason and fail. Both the idempotence check and the
# write's effect use this predicate (review 20f06b4c, F1).
check_staged_patch() {
    local moved
    read_stored stored-narrow narrow
    if [ "$GET_RC" -ne 0 ] || [ "$CHECK_RC" -gt 1 ] || ! has_summary "$WORK/stored-narrow.out"; then
        echo "could not verify the stored config against the narrowed patch (get exit $GET_RC, check-declared.sh exit $CHECK_RC)"
        return 1
    fi
    if [ "$CHECK_RC" -ne 0 ]; then
        echo "the config stored for the next boot does not carry the narrowed patch: $(findings "$WORK/stored-narrow.out" | tr '\n' ';' | cut -c1-600)"
        return 1
    fi

    read_stored stored-decl
    if [ "$GET_RC" -ne 0 ] || [ "$CHECK_RC" -gt 1 ] || ! has_summary "$WORK/stored-decl.out"; then
        echo "could not verify the stored config against the declaration (get exit $GET_RC, check-declared.sh exit $CHECK_RC)"
        return 1
    fi
    if ! moved="$(moved_entries stored-decl)"; then
        echo "could not compare the stored and running entries outside the narrowed patch"
        return 1
    fi
    if [ -n "$moved" ]; then
        echo "the config stored for the next boot carries the patch, and declared entries it did not carry are stored differently than they ran before the apply: ${moved% }"
        return 1
    fi

    read_back after
    if [ "$GET_RC" -ne 0 ] || [ "$CHECK_RC" -gt 1 ] || ! has_summary "$WORK/after.out"; then
        echo "could not verify the running config (get exit $GET_RC, check-declared.sh exit $CHECK_RC)"
        return 1
    fi
    if ! verdicts before > "$WORK/before.verdicts" || ! verdicts after > "$WORK/after.verdicts"; then
        echo "could not compare the running config's declared entries"
        return 1
    fi
    if ! cmp -s "$WORK/after.verdicts" "$WORK/before.verdicts"; then
        echo "the running config moved: it reads $(LC_ALL=C comm -13 "$WORK/before.verdicts" "$WORK/after.verdicts" | mask | tr '\n' ';') where it read $(LC_ALL=C comm -23 "$WORK/before.verdicts" "$WORK/after.verdicts" | mask | tr '\n' ';') before the apply — a staged apply changes nothing running"
        return 1
    fi
}

# --- the plan -----------------------------------------------------------------
render() {
    local uid present
    observe_install_disk
    read_back before
    # Kept: a narrowed plan reads the node again, and the plan states the
    # verdict of THIS read.
    BEFORE_RC="$CHECK_RC"
    [ "$GET_RC" -eq 0 ] \
        || node_fail "could not read $NODE's machine config through the talosconfig door ($(mask < "$WORK/before.get" | tr '\n' ' ')) — a node nobody read has no known state, so there is no plan"
    case "$CHECK_RC" in
        0 | 1)
            # Exit 0 or 1 is a verdict only beside the check's own summary
            # line: a check that died printing nothing would otherwise read
            # as "no findings", and the plan would say every entry is
            # ABSENT over a config nobody read (review be5ba8f7, finding 2).
            has_summary "$WORK/before.out" \
                || node_fail "check-declared.sh exited $CHECK_RC without its summary line, so it read nothing this plan could sign: $(mask < "$WORK/before.err" | tr '\n' ' ')" ;;
        2) node_refuse "check-declared.sh would not compare $NODE's live config with its declaration: $(mask < "$WORK/before.err" | tr '\n' ' ')" ;;
        *) node_fail "check-declared.sh could not read $NODE's live config (exit $CHECK_RC): $(mask < "$WORK/before.err" | tr '\n' ' ') — an effect nobody can read is not applied" ;;
    esac

    # EVERY declared entry that is not ABSENT, in every class (review
    # 9cb9af67, finding 1): any live entry could be one Talos's merge
    # appends a second copy of.
    present="$(grep -E '^(MATCH|DRIFT|DOUBLED) ' "$WORK/before.out" | awk '{ print $1 " " $2 }' | mask | tr '\n' ';')"
    # NARROW FIRST (backlog a3b1084f). With any declared entry live, the
    # whole declaration is never dry-run: Talos refuses it outright when
    # the copy it appends is not a no-reboot change. The first live plan
    # after 67e98635 landed (ops-request fa6fd412) dry-ran w-1's whole
    # declaration, Talos answered "this config change can't be applied in
    # immediate mode" over a second copy of the live seed files entry, and
    # the plan failed before narrow() was reached. narrow() refuses a DRIFT
    # before anything else and takes its own two dry runs of the narrowed
    # patch. The live entries are not the fault and stay (finding 2):
    # deleting a working mount or mirror to unblock this would break the
    # node.
    if [ -n "$present" ]; then
        narrow "$present"
    else
        # Every entry ABSENT — a fresh node: nothing live to append to, so
        # the whole declaration is dry-run, once and twice.
        dry 1
        judge_dry 1
        render_diff
        [ $((PLUS + MINUS)) -gt 0 ] \
            || node_refuse "$NODE already carries the declaration at $SHA: Talos's dry run changes nothing, so there is nothing to converge (and an applied plan is never run twice)"

        # Idempotence, measured by Talos: the same patch applied twice.
        dry 2
        judge_dry 2
        if cmp -s "$WORK/dry1.summary" "$WORK/dry2.summary" && cmp -s "$WORK/dry1.diff" "$WORK/dry2.diff"; then
            IDEM="idempotent: yes — Talos's dry run of the patch applied twice is the dry run of it applied once"
        else
            IDEM="idempotent: no — applied twice it would append again (Talos's merge appends list entries it cannot key); every entry it declares reads ABSENT live, so this run adds each once"
        fi
    fi

    uid="$(jq -r '.metadata.uid // "none"' "$WORK/node.json")"
    echo "plan: node-converge"
    echo "node: $NODE"
    echo "address: $NODE_ADDRESS"
    echo "estate role: $NODE_ROLE"
    echo "kubernetes node uid: $uid"
    echo "declaration: $REL at commit $SHA (blob $BLOB, the blob this checkout's HEAD carries)"
    [ -z "$INSTALL_DISK" ] || echo "install disk observation: $INSTALL_DISK"
    if [ "$STAGED" -eq 1 ]; then
        echo "command: talosctl -n $NODE_ADDRESS patch machineconfig --mode=staged --patch=<the narrowed patch below> — STAGED: Talos refused this patch in --mode=no-reboot (its words below), so it is stored as the config $NODE boots next and takes effect at $NODE's NEXT REBOOT; the running node does not change. This verb never reboots: the reboot is reboot-node $NODE, its own plan and passkey. Upgrade, reset and etcd membership are never this verb."
        echo "read-back: talosctl -n $NODE_ADDRESS get machineconfig persistent (the config stored for the next boot) through infra/cluster/talos/check-declared.sh $NODE against the narrowed patch until every entry it carries reads MATCH, and against the declaration with every other entry as the running config reads it now; and the running config (get machineconfig) reading every declared entry exactly as now. The live read-back is DEFERRED to after the reboot: plan-a-node-reboot $NODE, reboot-node $NODE, then plan-a-node-converge $NODE $SHA reads every declared entry live."
    elif [ "$NARROWED" -eq 1 ]; then
        echo "command: talosctl -n $NODE_ADDRESS patch machineconfig --mode=no-reboot --patch=<the narrowed patch below> — Talos applies it live and refuses it if it would need a reboot. Reboot, upgrade, reset and etcd membership are never this verb."
        echo "read-back: talosctl -n $NODE_ADDRESS get machineconfig, through infra/cluster/talos/check-declared.sh $NODE against the narrowed patch until every entry it carries reads MATCH, and against the declaration until every other entry reads as it does now."
    else
        echo "command: talosctl -n $NODE_ADDRESS patch machineconfig --mode=no-reboot --patch=<the declaration below> — Talos applies it live and refuses it if it would need a reboot. Reboot, upgrade, reset and etcd membership are never this verb."
        echo "read-back: talosctl -n $NODE_ADDRESS get machineconfig, through infra/cluster/talos/check-declared.sh $NODE against the declaration below, until every declared entry reads MATCH."
    fi
    echo
    echo "== the declaration ($(wc -l < "$WORK/decl/$NODE.yaml" | tr -d ' ') lines) =="
    cat "$WORK/decl/$NODE.yaml"
    echo
    echo "== $NODE against its declaration now (check-declared.sh, exit $BEFORE_RC; verdicts and keys, never live values) =="
    findings "$WORK/before.out"
    if [ "$NARROWED" -eq 1 ]; then
        echo
        echo "== the patch applied: the declaration narrowed to its entries ABSENT live (check-declared.sh --absent; $(wc -l < "$WORK/narrow/$NODE.yaml" | tr -d ' ') lines) =="
        cat "$WORK/narrow/$NODE.yaml"
        echo "narrowed patch documents: $(patch_documents "$WORK/narrow/$NODE.yaml")"
        echo "$NARROW_WHY"
    fi
    if [ "$STAGED" -eq 1 ]; then
        echo
        echo "== Talos refused the narrowed patch in --mode=no-reboot, so it is STAGED for $NODE's next reboot =="
        echo "talos: $STAGE_WORDS"
        echo "the change it would not apply live: ${STAGE_ENTRIES:-(Talos attached no diff)}"
    fi
    echo
    echo "== Talos's dry run ($(mode_flag)) =="
    cat "$WORK/dry1.summary"
    echo "$IDEM"
    echo "changed lines: +$PLUS -$MINUS"
    echo
    echo "== Talos's config diff (a context line shows its key only: a machine config's values include its keys and tokens) =="
    cat "$WORK/diff.rendered"
}

render > "$WORK/plan"
HASH="$(sha256sum "$WORK/plan" | cut -d' ' -f1)"

if [ "$PLAN" -eq 1 ]; then
    cat "$WORK/plan"
    echo "plan-sha256: $HASH" >&2
    exit 0
fi

# --- the write --------------------------------------------------------------
if [ "$HASH" != "$APPROVED" ]; then
    cat "$WORK/plan" >&2
    node_refuse "today's plan for $NODE (above) hashes to $HASH, not the approved plan $APPROVED — the node, its live config, Talos's diff or the declaration moved since the plan was signed (or this plan already ran). Nothing was applied; render and approve it again"
fi
cat "$WORK/plan"
echo
if [ "$STAGED" -eq 1 ]; then
    echo "node-converge: plan $APPROVED still holds — STAGING $REL at $SHA, narrowed to its $(entries "$(wc -l < "$WORK/applied.keys" | tr -d ' ')") ABSENT live, on $NODE ($NODE_ADDRESS) for its next reboot (--mode=staged: the running node does not change, and nothing reboots it)"
elif [ "$NARROWED" -eq 1 ]; then
    echo "node-converge: plan $APPROVED still holds — applying $REL at $SHA, narrowed to its $(entries "$(wc -l < "$WORK/applied.keys" | tr -d ' ')") ABSENT live, to $NODE ($NODE_ADDRESS)"
else
    echo "node-converge: plan $APPROVED still holds — applying $REL at $SHA to $NODE ($NODE_ADDRESS)"
fi

# The apply is given a minute inside its container, as the door bounds
# every talosctl call (ops_talosctl); a dry run is given the door's default.
TA="$(BOSS_TALOS_TIMEOUT_S="${BOSS_NODE_CONVERGE_APPLY_TIMEOUT_S:-60}" ops_talosctl)"
# shellcheck disable=SC2086 # TA is one line the door prints to be word-split
if ! $TA -n "$NODE_ADDRESS" patch machineconfig "$(mode_flag)" "--patch=$PATCH" < /dev/null > "$WORK/apply.out" 2> "$WORK/apply.err"; then
    # A refusal is quoted as the dry run's is — talosctl's words, then the
    # changed lines reboot_entries withholds by shape — and never printed
    # whole: its diff would reach the record through mask alone, whose
    # floor is 40 characters (backlog 34354fdb).
    if no_reboot_refusal "$WORK/apply.err"; then
        unapplied="$(reboot_entries "$WORK/apply.err")"
        node_refuse "Talos refused to apply $REL to $NODE without a reboot ($(talos_words "$WORK/apply.err")${unapplied:+; the change it would not apply live: $unapplied}) — nothing was applied, and a reboot is never this verb"
    fi
    mask < "$WORK/apply.err" | sed 's/^/    /' >&2
    node_fail "talosctl -n $NODE_ADDRESS patch machineconfig failed (its words above) — this run cannot say whether $NODE took the patch; read it with plan-a-node-converge before anything else"
fi
applied_at="$(date -u +%s)"
mask < "$WORK/apply.out" | sed 's/^/    /'
mask < "$WORK/apply.err" | sed 's/^/    /'

# --- the staged read-back (backlog 61934727) --------------------------------
# Nothing restarts and nothing is live until the reboot, so the effect is
# the config STORED for the next boot — every entry the patch carries
# MATCH, every other declared entry stored as it read running before the
# apply — and the RUNNING config reading every declared entry exactly as
# before (a staged apply that moved the running node is not the act the
# passkey signed). Talos stores it before it answers; the read is polled
# up to WAIT_S only to ride out a read that could not look.
if [ "$STAGED" -eq 1 ]; then
    echo "node-converge: Talos accepted the staged patch on $NODE — reading back the config stored for its next boot and the running config (up to ${WAIT_S}s)"
    start="$(date -u +%s)"
    while :; do
        elapsed=$(($(date -u +%s) - start))
        if said="$(check_staged_patch)"; then
            findings "$WORK/stored-narrow.out"
            echo "node-converge: $NODE has staged the $(entries "$(wc -l < "$WORK/applied.keys" | tr -d ' ')") it applied of its declaration at $SHA for its next reboot — check-declared.sh $NODE exits 0 against the patch applied in the config stored for the next boot, each entry MATCH, every other declared entry stored as it runs, and the running config reads every declared entry as it did before the apply; the live read-back is deferred to after reboot-node $NODE"
            exit 0
        fi
        if [ "$elapsed" -ge "$WAIT_S" ]; then
            node_fail "Talos accepted the staged patch on $NODE, and after ${elapsed}s it is NOT proven staged: $said. Nothing rebooted $NODE — read it again with plan-a-node-converge $NODE $SHA"
        fi
        sleep "$POLL_S"
    done
fi

echo "node-converge: Talos accepted the patch on $NODE — reading it back (up to ${WAIT_S}s: the live machine config through check-declared.sh, then the Node Ready with its kubelet lease renewed at least ${SETTLE_S}s after the apply)"

# node_live — the Node as the cluster states it after the apply: READY
# (its Ready condition) and RENEW_S (the epoch of its kubelet lease's
# renewTime, kube-node-lease/<node>). WHY BOTH (review 9cb9af67, finding
# 3): every change these classes make live (but a node annotation, which
# Talos writes onto the Node object, e14a472d) restarts or reconfigures
# the kubelet or containerd, and Talos does not validate extraConfig
# against KubeletConfiguration — so a config that reads MATCH can sit
# under a kubelet that never came back. Ready alone can be stale: the
# Node keeps its last condition for the controller's grace period. The
# lease is renewed every ~10 s by a running kubelet only, so one renewed
# SETTLE_S after the apply is a kubelet running after the restart.
node_live() {
    READY="unread"
    RENEW="unread"
    RENEW_S=""
    # shellcheck disable=SC2086 # K is one line the door prints to be word-split
    if $K get node "$NODE" -o json --request-timeout=20s > "$WORK/live-node.json" 2> "$WORK/live-node.err"; then
        READY="$(jq -r '[(.status.conditions // [])[] | select(.type == "Ready") | .status] | .[0] // "none"' "$WORK/live-node.json" 2>/dev/null)"
    else
        READY="unread: $(mask < "$WORK/live-node.err" | tr '\n' ' ' | cut -c1-200)"
    fi
    # shellcheck disable=SC2086
    if $K get lease "$NODE" -n kube-node-lease -o json --request-timeout=20s > "$WORK/lease.json" 2> "$WORK/lease.err"; then
        RENEW="$(jq -r '.spec.renewTime // "none"' "$WORK/lease.json" 2>/dev/null)"
        case "${RENEW:-none}" in none) ;; *) RENEW_S="$(date -u -d "$RENEW" +%s 2>/dev/null)" ;; esac
    else
        RENEW="unread: $(mask < "$WORK/lease.err" | tr '\n' ' ' | cut -c1-200)"
    fi
}

# --- the read-back ------------------------------------------------------------
# THE VERDICT IS THE READ AT THE END OF THE BOUND (review be5ba8f7,
# finding 5). A change that restarts containerd but not the kubelet (a
# registry mirror) can report the node NotReady a status update after the
# kubelet's first fresh lease, so a node proven back early is read again:
# the loop runs until WAIT_S has passed, and only a read taken at or after
# it — config MATCH, Ready=True, lease fresh — prints the effect. Every
# successful run therefore takes the whole bound (120 s by default).
start="$(date -u +%s)"
said="not read yet"
seen_back=no
while :; do
    elapsed=$(($(date -u +%s) - start))
    read_back after
    good=no
    config_ok=no
    if [ "$GET_RC" -ne 0 ]; then
        said="the machine config did not read: $(mask < "$WORK/after.get" | tr '\n' ' ' | cut -c1-300)"
    elif [ "$NARROWED" -eq 1 ]; then
        # A narrowed patch: the declaration may still read findings it did
        # not carry (a DOUBLED entry is left as found), so its read must
        # only have FINISHED; the patch applied must read every entry
        # MATCH; and every entry it did not carry must read exactly as it
        # did before the apply.
        if [ "$CHECK_RC" -gt 1 ] || ! has_summary "$WORK/after.out"; then
            said="check-declared.sh exit $CHECK_RC against the declaration: $(findings "$WORK/after.out" | tr '\n' ';' | cut -c1-600) $(mask < "$WORK/after.err" | tr '\n' ' ' | cut -c1-300)"
        else
            moved="$(moved_entries)"
            read_back after-narrow narrow
            if [ "$GET_RC" -ne 0 ]; then
                said="the machine config did not read: $(mask < "$WORK/after-narrow.get" | tr '\n' ' ' | cut -c1-300)"
            elif [ "$CHECK_RC" -ne 0 ] || ! has_summary "$WORK/after-narrow.out"; then
                said="check-declared.sh exit $CHECK_RC against the patch applied: $(findings "$WORK/after-narrow.out" | tr '\n' ';' | cut -c1-600) $(mask < "$WORK/after-narrow.err" | tr '\n' ' ' | cut -c1-300)"
            elif [ -n "$moved" ]; then
                said="every entry the patch applied reads MATCH, and declared entries it did not carry read differently than before the apply: ${moved% }"
            else
                config_ok=yes
                config_says="the machine config reads every entry the patch applied MATCH and every other declared entry as before"
            fi
        fi
    elif [ "$CHECK_RC" -ne 0 ] || ! has_summary "$WORK/after.out"; then
        said="check-declared.sh exit $CHECK_RC: $(findings "$WORK/after.out" | tr '\n' ';' | cut -c1-600) $(mask < "$WORK/after.err" | tr '\n' ' ' | cut -c1-300)"
    else
        config_ok=yes
        config_says="the machine config reads every declared entry MATCH"
    fi
    if [ "$config_ok" = yes ]; then
        node_live
        case "${RENEW_S:-empty}" in empty | *[!0-9]*) fresh=no ;; *) [ "$RENEW_S" -ge $((applied_at + SETTLE_S)) ] && fresh=yes || fresh=no ;; esac
        if [ "$READY" = True ] && [ "$fresh" = yes ]; then
            good=yes
            seen_back=yes
            said="the Node was back (Ready=True, lease renewed $((RENEW_S - applied_at))s after the apply) and is read again at the end of the ${WAIT_S}s bound"
        elif [ "$seen_back" = yes ]; then
            said="$config_says, and the Node was back and is NOT any more: Ready=$READY, kubelet lease renewTime $RENEW"
        else
            said="$config_says, and the Node is NOT proven back: Ready=$READY, kubelet lease renewTime $RENEW (it must be at least ${SETTLE_S}s after the apply)"
        fi
    fi
    if [ "$elapsed" -ge "$WAIT_S" ]; then
        if [ "$good" = yes ]; then
            findings "$WORK/after.out"
            if [ "$NARROWED" -eq 1 ]; then
                echo "node-converge: $NODE reads back the $(entries "$(wc -l < "$WORK/applied.keys" | tr -d ' ')") it applied of its declaration at $SHA — check-declared.sh $NODE exits 0 against the patch applied, each entry MATCH, every other declared entry reads as it did before the apply, and Node $NODE Ready=True with its kubelet lease renewed $((RENEW_S - applied_at))s after the apply (after ${elapsed}s)"
            else
                echo "node-converge: $NODE reads back its declaration at $SHA — check-declared.sh $NODE exits 0 against the live machine config, every declared entry MATCH, and Node $NODE Ready=True with its kubelet lease renewed $((RENEW_S - applied_at))s after the apply (after ${elapsed}s)"
            fi
            exit 0
        fi
        node_fail "Talos accepted the patch on $NODE, and after ${elapsed}s it is NOT proven to carry its declaration: $said. The patch stands — read it again with plan-a-node-converge $NODE $SHA"
    fi
    sleep "$POLL_S"
done
