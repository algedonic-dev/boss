#!/usr/bin/env bash
# Measure the recovery-kit writer's hub-to-forge SSH leg (0697c8fe).
# The ops packet supplies neither a destination nor an SSH credential.
set -euo pipefail

ME=reach-recovery-kit-ssh
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ESTATE="$HERE/../estate/estate.toml"

refuse() { echo "$ME: REFUSED — $*" >&2; exit 78; }

[ "$#" -eq 0 ] || refuse "takes no arguments"
command -v boss >/dev/null || refuse "boss reach is unavailable"

# shellcheck source=infra/lib/host-check.sh
. "$HERE/../lib/host-check.sh"
unset BOSS_FIRST_INSTALL_AS BOSS_HOST_CHECK_ESTATE
host_command boss
host_check boss-gcp "$ME"

# Read the same estate value the kit writer uses for its SSH destination.
# Multiple matches produce multiple lines, which the single-address check rejects.
forge_host="$(sed -n '/^[[:space:]]*\[/q; s/^[[:space:]]*forge_host[[:space:]]*=[[:space:]]*"\([^"]*\)"[[:space:]]*\(#.*\)\?$/\1/p' "$ESTATE")" ||
    refuse "cannot read the forge destination from estate.toml"
[[ "$forge_host" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] ||
    refuse "estate.toml must declare one forge_host IPv4 address"

exec boss reach "$forge_host" 22
