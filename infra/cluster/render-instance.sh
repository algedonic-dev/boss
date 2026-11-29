#!/usr/bin/env bash
#
# render-instance.sh — ONE manifest source, rendered per instance.
#
#   render-instance.sh <namespace> <tenant-dir> <sim> <hostname> <guest> [<site>]
#       the instance manifests for that instance, on stdout, one YAML
#       stream; <site> is the optional site hostname (none without it)
#   render-instance.sh <namespace> <tenant-dir> <sim> <hostname> <guest> [<site>] --out-dir DIR
#       the same, one file per manifest (the source's basenames) in DIR
#   render-instance.sh --all DIR       every instance in instances.toml
#       into DIR/<namespace>/; the source instance's directory also gets
#       every `pipeline` manifest, copied as written
#   render-instance.sh --instances     name<TAB>namespace<TAB>tenant<TAB>sim<TAB>hostname<TAB>shares-with<TAB>tenant-repo<TAB>tenant-ref<TAB>site
#       per instance, in file order — what the converge iterates. The
#       sixth column is the NAMESPACE of the instance this one copies
#       its shared Secrets from (`shares_with` in instances.toml; backlog
#       dc1bc724), empty when it declares none. The third is the
#       DIRECTORY the pod reads under /opt/boss (`tenant_dir`, or the
#       literal `tenant` for a repo-sourced instance); the seventh and
#       eighth are `tenant_repo` and `tenant_ref`, empty for an
#       image-sourced one (backlog f4f5c387); the ninth is the SITE
#       hostname (`site`; design b64c4377), empty for an instance
#       without one — every reader keeps an empty column in place
#       (cluster-deploy-lib.sh instance_rows)
#   render-instance.sh --source        the source instance's namespace (the
#       one the files are written for; its render is the identity)
#   render-instance.sh --roster        file<TAB>set per manifest, or a refusal
#
# WHY (backlog 07d7549c car 1; design ffc83387, decided by David
# 2026-09-16). playground.algedonic.dev is a SECOND NAMESPACE on the
# current cluster, and both prod (namespace boss) and the playground
# converge on every train. Every manifest under infra/cluster/manifests/
# hard-codes `namespace: boss`, one tenant path, BOSS_SIM_ENABLED=false
# and one public hostname. A second namespace as a second copy of the
# YAML is the pair CLAUDE.md §9a bans — twenty-one files that would
# drift on the first car that edits one directory and not the other.
#
# So the directory stays the ONE source, written for exactly one
# instance (`source` in infra/cluster/instances.toml — prod), and any
# other instance is that directory with four values substituted for the
# source's — the idiom `manifests_with_image` in
# infra/forge/cluster-deploy-lib.sh already uses to put the converged
# image sha into the applied copy. Rendering the source instance is the
# identity by construction, and crates/core/boss-testing/tests/
# render_instance_sh.rs holds the prod render BYTE-IDENTICAL to the
# directory: landing this changed nothing live.
#
# WHAT IS SUBSTITUTED, for an instance other than the source:
#   * `namespace: <source>` on every object, and the Namespace object's
#     own name;
#   * `.<source>.svc.cluster.local` — the in-cluster DNS names by which
#     the chores reach the instance's jobs door and the tunnel connector
#     reaches the instance's gateway;
#   * the tenant directory under /opt/boss/ — BOSS_TENANT_DIR on the boss
#     container (backlog f4f5c387): /opt/boss/<tenant_dir> for a
#     directory the image ships, /opt/boss/tenant for a `tenant_repo`
#     the converge delivers as a ConfigMap (instances.toml says how);
#   * the BOSS_SIM_ENABLED value;
#   * the BOSS_GUEST_ACCESS value — `guest = false | "basic" | "audit"`
#     in instances.toml, rendered "0" | "basic" | "audit", spellings the
#     gateway's GuestAccess parses (backlog 0d2d7daa, 2026-09-16:
#     anonymous read-only sessions are right for the public example and
#     wrong for the operating company's site, so each instance says;
#     design 2830b6b7, 2026-09-25: and says WHICH read — a basic
#     `visitor`, or the system-audit read the playground opts into);
#   * the public hostname (BOSS_PUBLIC_URL — since 21c17ebc, 2026-09-17,
#     there is no TLS front: Cloudflare terminates TLS at the edge and
#     the tunnel proxies to the gateway), everywhere the source's appears;
#   * the SITE hostname — BOSS_SITE_HOST on the boss container (design
#     b64c4377): the instance's `site`, or `""` for an instance that
#     declares none, which the gateway reads as "no site". Nothing
#     else about the site is substituted: BOSS_SITE_DIR and the
#     optional boss-site mount are the same for every instance, and an
#     instance without a site simply has an empty mount;
#   * the BOOTSTRAP IDENTITY — BOSS_BOOTSTRAP_ADMIN_EMAIL (and
#     BOSS_DEFAULT_USER_EMAIL beside it), the address
#     boss-operator-baseline-seed makes the instance's platform-admin:
#     the instance's own `bootstrap_admin` (backlog abf0ce29,
#     2026-11-29; until then every instance inherited the source's, so
#     the public instance was declared to hold the operator's own
#     address on a roster its anonymous guests read). A namespace no
#     row declares, in the positional form, renders it EMPTY, which
#     boss-init refuses to start on;
#   * and the LoadBalancer IP pins (io.cilium/lb-ipam-ips,
#     metallb.universe.tf/loadBalancerIPs, spec.loadBalancerIP) are
#     COMMENTED OUT — only one Service on the LAN can hold an address,
#     the source's copy holds it, and the pool assigns the rest.
#     Commented rather than deleted so the rendered file still says what
#     prod holds.
#
# WHICH MANIFESTS. infra/cluster/instance-manifests.txt classifies every
# file in the directory as `instance` (rendered per instance) or
# `pipeline` (applied once, as written, in the source's namespace set:
# the conductor, the dev pod, the gate seed, and the instance-shaped
# objects pinned to prod for the reason on their line). A file the
# roster does not classify, a roster line with no file, or a file in
# both sets is REFUSED by name before anything is rendered: a partial
# render reads as a full one.
#
# REFUSALS (exit 2, nothing rendered, the reason on stderr):
#   * a namespace that is not `boss` or `boss-<name>` — or is boss-dev,
#     the pipeline's;
#   * a tenant directory that is not examples/<name> (or `tenant`, the
#     delivered mount), or holds no tenant.toml / seeds/tenant.toml; an
#     instance declaring both `tenant_dir` and `tenant_repo`, neither,
#     a repo without a ref or a ref without a repo, a repo that is not
#     `owner/name` — or the RETIRED `tenant = "<manifest path>"` key,
#     which must not read as "no source";
#   * a sim value that is not true or false; a guest value that is not
#     false, basic or audit (or is missing — silence must not read as
#     "guests may read"; or is `true`, refused by name because it does
#     not say which read); a hostname that is not one;
#   * a site that is not a hostname, that equals any instance's
#     hostname or another instance's site (one name, two routes), or
#     that is declared on an image-sourced instance — the converge
#     stages a site from a tenant CHECKOUT, so a site needs tenant_repo;
#   * a missing `bootstrap_admin`, or one that is not an address; on an
#     instance other than the source, one at the source address's domain
#     or under it; and, after rendering one, any line of any file
#     (comments included) that carries an address at that domain — what
#     catches the next variable that spells a company mailbox. These
#     refusals name a file and a line, never an address: a refusal that
#     prints one has copied it into the converge journal;
#   * a `shares_with` that names no instance in the file, or the
#     instance itself — the converge copies shared Secrets from the
#     namespace this resolves to, and an unknown source must not read
#     as "shares with nobody";
#   * a roster that does not match the directory (above);
#   * a SOURCE value the instance manifests do not carry. The source's
#     values in instances.toml must be what the files say; a prod entry
#     that drifted (www while the files still say boss) would turn every
#     other instance's substitution into a no-op that answers instead of
#     erroring — the class of failure CLAUDE.md §Doors ends on.
#
# BOSS_CLUSTER_TREE overrides the tree root (fixture trees in tests),
# exactly as infra/cluster/undeclared-objects.sh reads it.
set -euo pipefail

ME=render-instance
REFUSED=2
TREE="${BOSS_CLUSTER_TREE:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
DIR="$TREE/infra/cluster/manifests"
ROSTER="$TREE/infra/cluster/instance-manifests.txt"
INSTANCES="$TREE/infra/cluster/instances.toml"

refuse() { # <headline> [detail lines...]
    printf '%s: REFUSED — %s\n' "$ME" "$1" >&2
    shift
    local l
    for l in "$@"; do printf '  %s\n' "$l" >&2; done
    exit "$REFUSED"
}

usage() {
    refuse "usage" \
        "$ME <namespace> <tenant> <sim: true|false> <hostname> <guest: false|basic|audit> [<site>] [--out-dir DIR]" \
        "$ME --all DIR | --instances | --roster"
}

[ -d "$DIR" ] || refuse "$DIR does not exist"
[ -f "$ROSTER" ] || refuse "$ROSTER does not exist — every manifest must be classified instance or pipeline"
[ -f "$INSTANCES" ] || refuse "$INSTANCES does not exist — nothing says which instances to render"

# --- the roster ------------------------------------------------------------
# file<TAB>set, refusing every way the roster and the directory can
# disagree. Every entry of the directory except README.md must be a
# `.yaml` the roster names (a `.yml`, a dotfile, a subdirectory is a
# manifest the converge would never apply — the refusal
# manifests_the_converge_ignores makes, made here too because this is
# what stages the apply now).
roster() {
    local file set problems="" seen="" entry
    while read -r file set rest; do
        case "$file" in ''|'#'*) continue ;; esac
        [ -n "$rest" ] && problems="$problems"$'\n'"  $file: extra text on its line ($rest)"
        case "$set" in
            instance|pipeline) ;;
            *) problems="$problems"$'\n'"  $file: set is \`$set\` — the sets are instance and pipeline" ;;
        esac
        case "$seen" in *"|$file|"*) problems="$problems"$'\n'"  $file: named more than once" ;; esac
        seen="$seen|$file|"
        [ -f "$DIR/$file" ] || problems="$problems"$'\n'"  $file: named in the roster, not in $DIR"
        printf '%s\t%s\n' "$file" "$set"
    done < "$ROSTER" > "$TMP/roster"
    for entry in "$DIR"/* "$DIR"/.[!.]*; do
        [ -e "$entry" ] || continue
        file="${entry##*/}"
        [ "$file" = README.md ] && continue
        case "$seen" in
            *"|$file|"*) ;;
            *) problems="$problems"$'\n'"  $file: in $DIR, not classified in ${ROSTER#"$TREE"/} — add it as instance (rendered per instance) or pipeline (applied once, in prod)" ;;
        esac
    done
    if [ -n "$problems" ]; then
        refuse "the roster and the manifests directory disagree; nothing rendered" "${problems#$'\n'}"
    fi
    cat "$TMP/roster"
}
in_set() { # <set>  -> basenames, one per line, in roster order
    awk -F'\t' -v s="$1" '$2 == s { print $1 }' "$TMP/roster"
}

# --- instances.toml --------------------------------------------------------
# `key = "value"` / `key = true` under `[name]`; `source = "prod"` above
# the first header. Read with awk, not a TOML parser (roles.toml's rule).
param() { # <section or "" for top level> <key>
    awk -v s="$1" -v k="$2" '
        /^[[:space:]]*#/ || /^[[:space:]]*$/ { next }
        /^\[/ { cur = $0; sub(/^\[/, "", cur); sub(/\]$/, "", cur); next }
        cur == s && $1 == k { sub(/^[^=]*=[[:space:]]*/, ""); gsub(/"/, ""); print; exit }
    ' "$INSTANCES"
}
sections() { grep -oE '^\[[A-Za-z0-9_-]+\]$' "$INSTANCES" | tr -d '[]'; }

# --- parameter validation ---------------------------------------------------
check_namespace() {
    [[ "$1" =~ ^boss(-[a-z0-9]+)*$ ]] || refuse "namespace \`$1\`: an instance namespace is \`boss\` or \`boss-<name>\` (lowercase, digits, hyphens)"
    [ "$1" != boss-dev ] && return 0
    refuse "namespace \`boss-dev\` is the pipeline's namespace, not an instance"
}
# check_tenant <dir> [<where>] — the directory the pod reads under
# /opt/boss: examples/<name> in the tree, holding tenant.toml or
# seeds/tenant.toml (docs/tenant-contract.md accepts both spellings),
# or the literal `tenant` — the mount a `tenant_repo` is delivered at,
# which is nowhere in the tree by design. <where> names the instance in
# a refusal when the value came from instances.toml.
check_tenant() {
    local where="${2:+ ($2)}"
    [ "$1" = tenant ] && return 0
    [[ "$1" =~ ^examples/[A-Za-z0-9_-]+$ ]] || refuse "tenant_dir \`$1\`$where: a tenant directory is examples/<name>, repo-relative (or a tenant_repo, delivered at /opt/boss/tenant)"
    [ -f "$TREE/$1/tenant.toml" ] || [ -f "$TREE/$1/seeds/tenant.toml" ] \
        || refuse "tenant_dir \`$1\`$where: no tenant.toml or seeds/tenant.toml under $TREE/$1 — not a tenant directory"
}
# tenant_of <section> — the directory the instance's pod reads under
# /opt/boss, from ONE of two sources in instances.toml (backlog
# f4f5c387): `tenant_dir` (a directory the image ships) or `tenant_repo`
# + `tenant_ref` (a forge repo the converge delivers at /opt/boss/tenant).
# Every other combination is refused by name, including the RETIRED
# `tenant = "<manifest path>"` key — a stale line must not read as
# "no source" any more than an unknown shares_with reads as "nobody".
tenant_of() {
    local s="$1" d r ref where
    where="${INSTANCES#"$TREE"/}: instance [$s]"
    [ -z "$(param "$s" tenant)" ] || refuse "$where declares \`tenant = …\`, the manifest-path key retired by f4f5c387 — declare tenant_dir = \"examples/<name>\" (the directory) or tenant_repo + tenant_ref"
    d=$(param "$s" tenant_dir); r=$(param "$s" tenant_repo); ref=$(param "$s" tenant_ref)
    if [ -n "$d" ] && { [ -n "$r" ] || [ -n "$ref" ]; }; then
        refuse "$where declares tenant_dir AND tenant_repo/tenant_ref — a tenant has one source"
    fi
    if [ -n "$r" ] || [ -n "$ref" ]; then
        [ -n "$r" ] || refuse "$where declares tenant_ref = \"$ref\" with no tenant_repo"
        [ -n "$ref" ] || refuse "$where declares tenant_repo = \"$r\" with no tenant_ref — which branch or tag is delivered?"
        [[ "$r" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || refuse "$where: tenant_repo \`$r\` is not owner/name on the forge"
        [[ "$ref" =~ ^[A-Za-z0-9_./-]+$ ]] && [[ "$ref" != *..* ]] || refuse "$where: tenant_ref \`$ref\` is not a branch or tag name"
        printf 'tenant\n'
        return 0
    fi
    [ -n "$d" ] || refuse "$where must declare its tenant source: tenant_dir = \"examples/<name>\", or tenant_repo + tenant_ref"
    check_tenant "$d" "[$s]"
    printf '%s\n' "$d"
}
check_sim() {
    case "$1" in true|false) ;; *) refuse "sim \`$1\`: BOSS_SIM_ENABLED is true or false" ;; esac
}
# check_guest <answer> [<where>] — false | basic | audit (design
# 2830b6b7, decided 2026-09-25: one key, three answers). `true` is
# refused BY NAME: it said "a guest may read" before a guest had a
# choice of reads, and reading it as either answer would decide for the
# instance what the design asks it to declare.
check_guest() {
    local where="${2:+ ($2)}"
    case "$1" in
        false|basic|audit) ;;
        true) refuse "guest \`true\`$where no longer says which read a guest gets (design 2830b6b7) — declare guest = \"basic\" (a visitor: what the install's policy grants that role) or guest = \"audit\" (audit-readonly: Read on every shipped resource), or false for no guest" ;;
        *) refuse "guest \`$1\`$where: BOSS_GUEST_ACCESS is false, \"basic\" or \"audit\" (rendered \"0\", \"basic\", \"audit\")" ;;
    esac
}
# guest_value <false|basic|audit> — the string the manifest carries,
# one of the spellings boss-gateway's GuestAccess::from_env_value
# parses: "0" is Off, "basic" a visitor, "audit" audit-readonly. Never
# "1" (which the gateway still reads as basic, for installs that set it
# before the answer had three values), and never a role name.
guest_value() {
    case "$1" in
        false) printf '0\n' ;;
        *) printf '%s\n' "$1" ;;
    esac
}
# guest_of <section> — the instance's `guest`, refused by name when the
# line is missing: an instance that inherited a guest answer by silence
# would hand anonymous visitors the company's read-only view.
guest_of() {
    local v
    v=$(param "$1" guest)
    [ -n "$v" ] || refuse "${INSTANCES#"$TREE"/}: instance [$1] must declare guest = false | \"basic\" | \"audit\" (BOSS_GUEST_ACCESS — may an anonymous visitor read, and what?)"
    check_guest "$v" "${INSTANCES#"$TREE"/}: instance [$1]"
    printf '%s\n' "$v"
}
check_hostname() {
    [[ "$1" =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$ ]] || refuse "hostname \`$1\`: a public hostname is a lowercase DNS name with at least one dot"
}
# check_site <site> [<where>] — empty (no site) or a hostname.
check_site() {
    [ -z "$1" ] && return 0
    [[ "$1" =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$ ]] || refuse "site \`$1\`${2:+ ($2)}: a site hostname is a lowercase DNS name with at least one dot"
}
# site_of <section> — the instance's optional `site` (design b64c4377):
# the second public hostname its gateway answers from the tenant repo's
# site/ directory. Empty when it declares none. Refused by name when it
# is not a hostname, when it is an instance hostname or another
# instance's site (one name must route to one gateway — the tunnel
# renders a rule per name), or when the instance is image-sourced (the
# converge stages a site from a tenant CHECKOUT, which an image-sourced
# instance has none of).
site_of() {
    local s="$1" v o where
    where="${INSTANCES#"$TREE"/}: instance [$s]"
    v=$(param "$s" site)
    [ -n "$v" ] || return 0
    check_site "$v" "[$s]"
    [ -n "$(param "$s" tenant_repo)" ] \
        || refuse "$where declares site = \"$v\" on an image-sourced tenant — a site is staged from the tenant checkout, so it needs tenant_repo + tenant_ref"
    for o in $(sections); do
        [ "$(param "$o" hostname)" != "$v" ] \
            || refuse "$where declares site = \"$v\", which is instance [$o]'s hostname — one name, one route"
        [ "$o" = "$s" ] && continue
        [ "$(param "$o" site)" != "$v" ] \
            || refuse "$where declares site = \"$v\", which is instance [$o]'s site too — one name, one route"
    done
    printf '%s\n' "$v"
}
# The variables that name an instance's operator: the lines the
# bootstrap identity is substituted on.
IDENTITY='BOSS_(BOOTSTRAP_ADMIN|DEFAULT_USER)_EMAIL'
# bootstrap_of <section> — the instance's `bootstrap_admin`, refused by
# name when it is missing, not an address, or (on an instance other than
# the source) a company address: one at the source's own domain or a
# subdomain of it. Prints nothing when neither the manifests nor the
# source name an operator, where there is nothing to declare. No refusal here
# prints the address.
bootstrap_of() {
    local s="$1" v domain company where
    where="${INSTANCES#"$TREE"/}: instance [$s]"
    [ "$NAMES_OPERATOR" = yes ] || return 0
    v=$(param "$s" bootstrap_admin)
    [ -n "$v" ] || refuse "$where must declare bootstrap_admin = \"<address>\" (BOSS_BOOTSTRAP_ADMIN_EMAIL — whom does this instance's roster hold as platform-admin?)"
    [[ "$v" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]] \
        || refuse "$where: bootstrap_admin is not an address"
    if [ "$s" != "$SRC" ]; then
        domain="${v##*@}"; company="${SRC_ADMIN##*@}"
        case ".${domain,,}" in
            *".${company,,}") refuse "$where: bootstrap_admin is a company address — [$SRC]'s own domain. Another instance's operator is a synthetic address on a reserved domain (abf0ce29)" ;;
        esac
    fi
    printf '%s\n' "$v"
}
# admin_of_ns <namespace> — the same, by namespace: the declared row's
# value, or nothing for a namespace no row declares.
admin_of_ns() {
    local s
    for s in $(sections); do
        [ "$(param "$s" namespace)" = "$1" ] || continue
        bootstrap_of "$s"
        return
    done
}
# no_company_address <namespace> <dir> — the render of an instance other
# than the source, read back: no line of it may carry an address at the
# source's domain. Names the file and line, never the address.
no_company_address() {
    local ns="$1" dir="$2" found rc=0
    [ "$ns" != "$SRC_NS" ] && [ -n "$SRC_ADMIN" ] || return 0
    found=$(cd "$dir" && grep -niE -- "@$(re_escape "${SRC_ADMIN##*@}")([^A-Za-z0-9-]|\$)" ./*) || rc=$?
    # 1 is grep's "no line matched"; anything past it read nothing.
    [ "$rc" -le 1 ] || refuse "the $ns render could not be read back for a company address; nothing rendered"
    [ -z "$found" ] || refuse "the $ns render carries a company address; nothing rendered" \
        "$(sed -E 's|^\./([^:]+:[0-9]+):.*|\1|' <<< "$found")"
}
# shares_with_ns <section> — the namespace of the instance <section>
# declares `shares_with`, empty when it declares none. The converge
# copies the instance's shared Secrets (forgejo-registry, resend —
# cluster-deploy-lib.sh provision_instance_secrets) from that namespace,
# so a value that names no instance is refused rather than read as
# "nobody": the instance would then wait on a person for Secrets it
# was declared to inherit.
shares_with_ns() {
    local s="$1" v
    v=$(param "$s" shares_with)
    [ -n "$v" ] || return 0
    [ "$v" != "$s" ] || refuse "${INSTANCES#"$TREE"/}: instance [$s] declares shares_with = \"$v\" — itself"
    # A here-string, not a pipe: `grep -q` exits at its match and a
    # producer still writing is SIGPIPE under pipefail.
    grep -qx -- "$v" <<< "$(sections)" || refuse "${INSTANCES#"$TREE"/}: instance [$s] declares shares_with = \"$v\", which is not an instance in this file"
    param "$v" namespace
}

# --- the source instance ----------------------------------------------------
# The values the files are WRITTEN with. Each is checked against the
# instance manifests, so the source entry cannot drift from the files.
load_source() {
    SRC=$(param "" source)
    [ -n "$SRC" ] || refuse "${INSTANCES#"$TREE"/}: no \`source = \"<instance>\"\` line — which instance are the files written for?"
    SRC_NS=$(param "$SRC" namespace); SRC_TENANT=$(tenant_of "$SRC") || exit $?
    SRC_SIM=$(param "$SRC" sim);      SRC_HOST=$(param "$SRC" hostname)
    SRC_GUEST=$(guest_of "$SRC") || exit $?
    SRC_SITE=$(site_of "$SRC") || exit $?
    [ -n "$SRC_NS" ] && [ -n "$SRC_TENANT" ] && [ -n "$SRC_SIM" ] && [ -n "$SRC_HOST" ] \
        || refuse "${INSTANCES#"$TREE"/}: source instance [$SRC] must declare namespace, a tenant source, sim, hostname and guest"
    check_namespace "$SRC_NS"; check_tenant "$SRC_TENANT"; check_sim "$SRC_SIM"; check_hostname "$SRC_HOST"
    local files=() f
    while read -r f; do files+=("$DIR/$f"); done < <(in_set instance)
    [ "${#files[@]}" -gt 0 ] || refuse "the roster names no instance manifest — nothing to render"
    grep -qE "^[[:space:]]*namespace: ${SRC_NS}\$" "${files[@]}" \
        || refuse "source namespace \`$SRC_NS\` appears on no instance manifest — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files"
    # The directory, whole: examples/brewery must not be read off
    # examples/brewery-two.
    grep -qE -- "/opt/boss/$(re_escape "$SRC_TENANT")([^A-Za-z0-9_./-]|$)" "${files[@]}" \
        || refuse "source tenant directory \`/opt/boss/$SRC_TENANT\` appears in no instance manifest (BOSS_TENANT_DIR) — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files"
    grep -qF -- "BOSS_SIM_ENABLED, value: \"$SRC_SIM\"" "${files[@]}" \
        || refuse "source sim \`$SRC_SIM\` is not the BOSS_SIM_ENABLED value in the instance manifests — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files"
    grep -qF -- "BOSS_GUEST_ACCESS, value: \"$(guest_value "$SRC_GUEST")\"" "${files[@]}" \
        || refuse "source guest \`$SRC_GUEST\` is not the BOSS_GUEST_ACCESS value (\"$(guest_value "$SRC_GUEST")\") in the instance manifests — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files"
    # The bootstrap identity: EVERY line that names an operator must
    # carry the source's declared address in the one spelling the
    # substitution reads, or another instance's render would leave that
    # line as it was. A tree whose manifests name none declares none.
    SRC_ADMIN=$(param "$SRC" bootstrap_admin); NAMES_OPERATOR=no
    if [ -n "$SRC_ADMIN" ] || grep -qE -- "^[^#]*$IDENTITY" "${files[@]}"; then
        NAMES_OPERATOR=yes
        SRC_ADMIN=$(bootstrap_of "$SRC") || exit $?
        grep -qE -- "$IDENTITY, value: $(re_escape "$SRC_ADMIN")\}" "${files[@]}" \
            || refuse "the source's bootstrap_admin is on no instance manifest — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files"
        drifted=$(grep -nE -- "^[^#]*$IDENTITY" "${files[@]}" /dev/null \
            | grep -vE -- "$IDENTITY, value: $(re_escape "$SRC_ADMIN")\}" \
            | sed -E 's|^([^:]+:[0-9]+):.*|\1|') || true
        [ -z "$drifted" ] || refuse "the source's bootstrap_admin is not what these lines carry — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files" "${drifted//"$DIR"\//}"
    fi
    grep -qF -- "$SRC_HOST" "${files[@]}" \
        || refuse "source hostname \`$SRC_HOST\` appears in no instance manifest — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files (BOSS_PUBLIC_URL is what it must be)"
    # The site line. A source WITH a site: the files must carry it. A
    # source WITHOUT one: the files must not carry a site (a value left
    # behind is the same drift the other way), and if any OTHER instance
    # declares a site the files must carry `BOSS_SITE_HOST, value: ""` —
    # the line that instance's substitution lands on, or it would
    # substitute nothing and answer instead of erroring. A tree where no
    # instance has a site needs no line at all.
    if [ -n "$SRC_SITE" ]; then
        grep -qF -- "BOSS_SITE_HOST, value: \"$SRC_SITE\"" "${files[@]}" \
            || refuse "source site \`$SRC_SITE\` is not the BOSS_SITE_HOST value in the instance manifests — ${INSTANCES#"$TREE"/} [$SRC] has drifted from the files (boss.yaml must carry BOSS_SITE_HOST, value: \"$SRC_SITE\")"
    else
        if grep -qE -- 'BOSS_SITE_HOST, value: "[^"]+"' "${files[@]}"; then
            refuse "the instance manifests carry a BOSS_SITE_HOST value while ${INSTANCES#"$TREE"/} [$SRC] declares no site — the files have drifted from the source (boss.yaml must carry BOSS_SITE_HOST, value: \"\", or [$SRC] must declare the site)"
        fi
        local other
        for other in $(sections); do
            [ -n "$(param "$other" site)" ] || continue
            grep -qF -- 'BOSS_SITE_HOST, value: ""' "${files[@]}" \
                || refuse "instance [$other] declares a site but the instance manifests carry no BOSS_SITE_HOST line to substitute it into — boss.yaml must carry BOSS_SITE_HOST, value: \"\" (the source [$SRC] has no site)"
            break
        done
    fi
}

re_escape() { printf '%s' "$1" | sed -e 's,[][\.*^$/|],\\&,g'; }

# Placement belongs to the instance row. A required node never becomes a
# preference when its worker, taints or volume topology cannot satisfy it.
stack_placement() { # <file> <namespace>
    local file="$1" ns="$2" section node="" role=true pg_role=true found="" declared
    if ! grep -qF '# stack-placement: begin' "$file"; then cat "$file"; return; fi
    for section in $(sections); do
        [ "$(param "$section" namespace)" = "$ns" ] || continue
        [ -z "$found" ] || refuse "ambiguous stack placement for namespace $ns"
        found="$section"
    done
    # The source remains the identity. Other instances, including the
    # legacy positional form, retain their prior database selector unless
    # their row explicitly opts into the data-node placement (eb93f511).
    [ "$ns" != "$SRC_NS" ] || pg_role=false
    if [ -n "$found" ]; then
        node=$(param "$found" stack_node); role=$(param "$found" stack_control_plane)
        [[ "$node" =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]] && [ "$node" != cp-1 ] \
            || refuse "instance [$found] must declare a required stack_node other than cp-1"
        case "$role" in true|false) ;; *) refuse "instance [$found] must declare stack_control_plane true or false" ;; esac
        declared=$(param "$found" postgres_control_plane)
        if [ -n "$declared" ]; then
            case "$declared" in true|false) pg_role="$declared" ;; *) refuse "instance [$found] postgres_control_plane must be true or false" ;; esac
        fi
    fi
    awk -v node="$node" -v role="$role" -v pg_role="$pg_role" '
        /# postgres-placement: begin/ {
            postgres=1; postgres_line=0; print
            next
        }
        /# postgres-placement: end/ { postgres=0; print; next }
        postgres && pg_role == "true" {
            # Preserve source line coordinates: standalone PVC attribution
            # joins declarations across rendered instances by file and line.
            postgres_line++
            if (postgres_line == 1) print "      nodeSelector:"
            else if (postgres_line == 2) print "        node-role.kubernetes.io/control-plane: \"\""
            else print ""
            next
        }
        /# stack-placement: begin/ { inside=1 }
        inside && role == "false" && /^      nodeSelector:$/ { next }
        inside && role == "false" && /^        node-role.kubernetes.io\/control-plane:/ { next }
        inside && node == "" && /operator: In, values: \["cp-3"\]/ { next }
        inside && /operator: In, values: \["cp-3"\]/ { sub(/values: \["cp-3"\]/, "values: [\"" node "\"]") }
        { print }
        /# stack-placement: end/ { inside=0 }
    ' "$file"
}

# --- one file, rendered --------------------------------------------------
render_file() { # <src file> <ns> <tenant> <sim> <hostname> <guest> <site>
    local f="$1" ns="$2" tenant="$3" sim="$4" host="$5" guest="$6" site="$7"
    local ns_re tenant_re host_re
    ns_re=$(re_escape "$SRC_NS"); tenant_re=$(re_escape "$SRC_TENANT"); host_re=$(re_escape "$SRC_HOST")
    local pins=() admin
    if [ "$ns" != "$SRC_NS" ]; then
        admin=$(admin_of_ns "$ns") || exit $?
        pins=(
            -e "s~^([[:space:]]*)((io\.cilium/lb-ipam-ips|metallb\.universe\.tf/loadBalancerIPs|loadBalancerIP): .*)\$~\1# \2  (not pinned outside the source instance: the LB pool assigns)~"
        )
        [ -z "$SRC_ADMIN" ] || pins+=(
            -e "s~($IDENTITY, value: )$(re_escape "$SRC_ADMIN")\}~\1${admin:-\"\"}}~"
        )
    fi
    # `${pins[@]+"${pins[@]}"}`: an empty array is unbound under set -u
    # on the bash this may run under (4.x on a host, 5.x on the pod).
    stack_placement "$f" "$ns" | sed -E \
        -e "s|^([[:space:]]*)namespace: ${ns_re}\$|\1namespace: ${ns}|" \
        -e "/^kind: Namespace\$/,/^  name: /s|^  name: ${ns_re}\$|  name: ${ns}|" \
        -e "s|\.${ns_re}\.svc\.cluster\.local|.${ns}.svc.cluster.local|g" \
        -e "s#/opt/boss/${tenant_re}([^A-Za-z0-9_./-]|\$)#/opt/boss/${tenant}\1#g" \
        -e "s|(BOSS_SIM_ENABLED, value: )\"${SRC_SIM}\"|\1\"${sim}\"|" \
        -e "s|(BOSS_GUEST_ACCESS, value: )\"$(guest_value "$SRC_GUEST")\"|\1\"$(guest_value "$guest")\"|" \
        -e "s|(BOSS_SITE_HOST, value: )\"$(re_escape "$SRC_SITE")\"|\1\"${site}\"|" \
        -e "s|${host_re}|${host}|g" \
        ${pins[@]+"${pins[@]}"}
}

# --- one instance, into a directory or a stream ---------------------------
render_instance() { # <ns> <tenant> <sim> <hostname> <guest> <site or ""> <out-dir or "-">
    local ns="$1" tenant="$2" sim="$3" host="$4" guest="$5" site="$6" out="$7" f first=1
    local stage="$TMP/stage/$1"
    check_namespace "$ns"; check_tenant "$tenant"; check_sim "$sim"; check_hostname "$host"; check_guest "$guest"; check_site "$site"
    # Rendered whole and read back BEFORE anything is emitted: a refusal
    # after the first file would read as a partial render.
    mkdir -p "$stage"
    while read -r f; do
        render_file "$DIR/$f" "$ns" "$tenant" "$sim" "$host" "$guest" "$site" > "$stage/$f"
    done < <(in_set instance)
    no_company_address "$ns" "$stage"
    if [ "$out" != - ]; then
        mkdir -p "$out"
    fi
    while read -r f; do
        if [ "$out" = - ]; then
            [ "$first" = 1 ] || printf -- '---\n'
            first=0
            cat "$stage/$f"
        else
            cp "$stage/$f" "$out/$f"
        fi
    done < <(in_set instance)
    # The pipeline set rides with the source instance, as written.
    if [ "$ns" = "$SRC_NS" ] && [ "$out" != - ]; then
        while read -r f; do cp "$DIR/$f" "$out/$f"; done < <(in_set pipeline)
    fi
}

TMP=$(mktemp -d) || exit 1
trap 'rm -rf "$TMP"' EXIT

case "${1:-}" in
    --roster)
        [ $# -eq 1 ] || usage
        roster
        ;;
    --source)
        [ $# -eq 1 ] || usage
        roster > /dev/null
        load_source
        printf '%s\n' "$SRC_NS"
        ;;
    --instances)
        [ $# -eq 1 ] || usage
        roster > /dev/null
        load_source
        # Every row resolves before any is printed: a refusal after the
        # first row would read as a shorter list.
        rows=""
        for s in $(sections); do
            share=$(shares_with_ns "$s") || exit $?
            tenant=$(tenant_of "$s") || exit $?
            site=$(site_of "$s") || exit $?
            rows="$rows$(printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s' "$s" "$(param "$s" namespace)" "$tenant" "$(param "$s" sim)" "$(param "$s" hostname)" "$share" "$(param "$s" tenant_repo)" "$(param "$s" tenant_ref)" "$site")"$'\n'
        done
        printf '%s' "$rows"
        ;;
    --all)
        [ $# -eq 2 ] && [ -n "$2" ] || usage
        roster > /dev/null
        load_source
        # Every `shares_with` and every tenant source resolves, or
        # nothing is rendered: the render stage is where the converge
        # first reads this file, and a refusal after the first instance's
        # directory exists would read as a partial render.
        for s in $(sections); do
            shares_with_ns "$s" > /dev/null; tenant_of "$s" > /dev/null; guest_of "$s" > /dev/null; site_of "$s" > /dev/null; bootstrap_of "$s" > /dev/null
            stack_placement "$DIR/boss.yaml" "$(param "$s" namespace)" > /dev/null
        done
        seen_ns=""
        for s in $(sections); do
            ns=$(param "$s" namespace); tenant=$(tenant_of "$s"); sim=$(param "$s" sim); host=$(param "$s" hostname); guest=$(guest_of "$s"); site=$(site_of "$s")
            [ -n "$ns" ] && [ -n "$tenant" ] && [ -n "$sim" ] && [ -n "$host" ] \
                || refuse "${INSTANCES#"$TREE"/}: instance [$s] must declare namespace, a tenant source, sim, hostname and guest"
            case "$seen_ns" in *"|$ns|"*) refuse "${INSTANCES#"$TREE"/}: two instances share namespace \`$ns\`" ;; esac
            seen_ns="$seen_ns|$ns|"
            render_instance "$ns" "$tenant" "$sim" "$host" "$guest" "$site" "$TMP/all/$ns"
        done
        # Every instance rendered and read back, or none is written: the
        # source renders first, and a later instance's refusal must not
        # leave it standing alone.
        mkdir -p "$2"
        cp -R "$TMP/all/." "$2/"
        ;;
    --*|'')
        usage
        ;;
    *)
        # Five positional parameters, an optional sixth (the site), an
        # optional trailing `--out-dir DIR`.
        out=-
        if [ $# -ge 2 ] && [ "${*: -2:1}" = --out-dir ] && [ -n "${*: -1}" ]; then
            out="${*: -1}"
            set -- "${@:1:$(($# - 2))}"
        fi
        case $# in
            5) site="" ;;
            6) site="$6" ;;
            *) usage ;;
        esac
        roster > /dev/null
        load_source
        render_instance "$1" "$2" "$3" "$4" "$5" "$site" "$out"
        ;;
esac
