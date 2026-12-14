#!/usr/bin/env bash
# arp-sysctl.sh ensure — the forge answers ARP only for an address on the
# interface the request arrived on, as converged config rather than a
# hand act. install.sh runs it, as root, on every forge converge.
#
# WHY THIS EXISTS (backlog 0258a5a3, 2026-12-04). The forge's Wi-Fi
# (wlp4s0, 192.168.1.197) shares one broadcast domain with the cluster
# LAN on enp3s0 (10.20.0.15), and Linux by default answers ARP for ANY
# local address on ANY interface (net.ipv4.conf.all.arp_ignore = 0). So
# the Wi-Fi answered "who has 10.20.0.15" too. At 04:16:43Z NetworkManager
# on enp3s0 took that answer for an address conflict with "host
# 50:C2:E8:D5:FF:2B" — the forge's own Wi-Fi — and the connected route
# 10.20.0.0/24 dev enp3s0 disappeared for 25 minutes: the ops runner, the
# converge and the image pulls from :3000 all timed out, and boss-gcp,
# which reaches the system of record only through this host's WireGuard
# spoke, went dark with them. Restored by a runtime `ip route add`, which
# the next NetworkManager reactivation rebuilds — and the fault recurs on
# the next Ethernet link bounce, because nothing in the tree held the
# forge's ARP behaviour at all.
#
# THE TWO SETTINGS. arp_ignore = 1: reply only when the address asked for
# is configured on the interface the request came in on — the Wi-Fi stops
# answering for 10.20.0.15, which is the conflict NetworkManager reacted
# to. arp_announce = 2: an ARP request this host sends names, as its
# source, the best local address for the target on the outgoing
# interface — 10.20.0.15 is never announced out of the Wi-Fi. Both are
# correct whether or not the Wi-Fi stays on this LAN, which is a later
# decision; nothing here touches NetworkManager, the Wi-Fi, wg0 or a
# route.
#
# ONLY `all`, NOT `default` OR A NAMED INTERFACE. For both keys the kernel
# uses the MAX of conf/all and conf/<interface> at the moment it answers
# or sends (Documentation/networking/ip-sysctl.rst), so `all` alone governs
# every interface, including one created after this ran — a re-plugged
# USB adapter, a reactivated Wi-Fi, a docker bridge. `default` would only
# seed new interfaces' own value, which the max already overrides; an
# interface name would be a fact about this host's hardware that the tree
# does not otherwise hold.
#
# APPLIED FROM THIS FILE ALONE, AND ONLY WHEN SOMETHING DIFFERS.
# `sysctl -p <file>` sets exactly these two keys. `sysctl --system` would
# re-apply every file under /etc/sysctl.d, /run and /usr/lib on every
# tick, resetting any value set at runtime that a file contradicts — on a
# host whose WireGuard spoke and forwarding were set up by hand and are
# not in the tree (infra/forge/OPERATIONS.md), that is a wider change than
# this car can see. A tick whose file is already right and whose kernel
# already reads the values writes nothing and applies nothing. At boot,
# systemd-sysctl applies the file with the rest; a later file setting
# either key differently would win there, and the next converge then
# finds the kernel drifted, names it, and puts the value back.
#
# EVERY VERDICT IS READ BACK. After any apply — and on a tick with none —
# each key is read from the kernel. A value that differs, or one that
# cannot be read, is REFUSED on stderr naming the key, what it reads and
# what was wanted, and exits 1, so the converge goes red and its packet
# says why (`arp_sysctl`). An unreadable value is never taken for a pass.
#
# SEAMS: INSTALL_SYSCTL_D (the drop-in's directory) and INSTALL_SYSCTL
# (the command), both judged by infra/lib/host-check.sh before anything is
# written. Pinned by crates/core/boss-testing/tests/forge_arp_sysctl_sh.rs
# and host_check_sh.rs.
set -euo pipefail

ME=arp-sysctl
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

SYSCTL_D="${INSTALL_SYSCTL_D:-/etc/sysctl.d}"
SYSCTL="${INSTALL_SYSCTL:-sysctl}"
DROP_IN="$SYSCTL_D/90-boss-forge-arp.conf"

# key=value, in the order they are written and read back.
WANT=(
    net.ipv4.conf.all.arp_ignore=1
    net.ipv4.conf.all.arp_announce=2
)

render() {
    echo "# Written by infra/forge/arp-sysctl.sh (run by infra/forge/install.sh on"
    echo "# every forge converge); a hand edit here is put back on the next tick."
    echo "# Backlog 0258a5a3: answer ARP only on the interface that holds the address."
    local kv
    for kv in "${WANT[@]}"; do
        echo "${kv%%=*} = ${kv#*=}"
    done
}

ensure() {
    # WHICH MACHINE THIS IS, BEFORE THE FILE AND THE APPLY (backlog
    # 62b09c57; infra/lib/host-check.sh carries the rule). With both
    # seams redirected this is a test and is asked nothing; with either at
    # the host's own default this machine must hold the forge's address,
    # or the exit is 78 and nothing is written or applied.
    # shellcheck source=infra/lib/host-check.sh
    . "$HERE/../lib/host-check.sh" 2>/dev/null \
        || { echo "$ME: REFUSED — $HERE/../lib/host-check.sh cannot be read, so which machine this is cannot be established; nothing was written" >&2; exit 78; }
    host_seam INSTALL_SYSCTL_D /etc/sysctl.d
    host_seam INSTALL_SYSCTL sysctl
    host_check forge "$ME"
    [ -z "$HOST_CHECK_VERDICT" ] || echo "$ME: host check — $HOST_CHECK_VERDICT"
    # shellcheck source=infra/run-summary.sh
    . "$HERE/../run-summary.sh"

    local apply="" why="" kv k v got err
    # THE FILE. Replaced by a rename only when its bytes differ, so a tick
    # with nothing to change leaves it as it stands.
    local want_file
    want_file="$(render)"
    if [ ! -f "$DROP_IN" ] || [ "$(cat -- "$DROP_IN" 2>/dev/null)" != "$want_file" ]; then
        if ! err="$( { install -d -m 0755 -- "$SYSCTL_D" \
            && printf '%s\n' "$want_file" > "$DROP_IN.new" \
            && chmod 0644 -- "$DROP_IN.new" \
            && mv -fT -- "$DROP_IN.new" "$DROP_IN"; } 2>&1 )"; then
            rm -f -- "$DROP_IN.new"
            echo "$ME: REFUSED — could not write $DROP_IN: $err" >&2
            run_summary_field arp_sysctl "REFUSED: could not write $DROP_IN"
            exit 1
        fi
        apply=1
        why="$DROP_IN written"
    fi

    # THE KERNEL, BEFORE: a value that drifted is named and put back.
    for kv in "${WANT[@]}"; do
        k="${kv%%=*}" v="${kv#*=}"
        got="$("$SYSCTL" -n "$k" 2>/dev/null)" || got="unreadable"
        if [ "$got" != "$v" ]; then
            apply=1
            why="${why:+$why; }$k was $got"
        fi
    done

    if [ -n "$apply" ]; then
        echo "$ME: applying $DROP_IN ($why)"
        # Its own output is printed whole; its exit is reported, and the
        # read-back below is the verdict either way.
        local apply_rc=0
        "$SYSCTL" -p "$DROP_IN" 2>&1 | sed "s/^/  $ME: /" || apply_rc=$?
        [ "$apply_rc" -eq 0 ] || echo "$ME: sysctl -p $DROP_IN exited $apply_rc — judged by the read-back below" >&2
    fi

    # THE READ-BACK, ALWAYS.
    local read_back="" refused=""
    for kv in "${WANT[@]}"; do
        k="${kv%%=*}" v="${kv#*=}"
        if ! got="$("$SYSCTL" -n "$k" 2>&1)"; then
            refused="${refused:+$refused; }$k cannot be read ($(printf '%s' "$got" | tr '\n' ' ' | cut -c1-200))"
            continue
        fi
        if [ "$got" != "$v" ]; then
            refused="${refused:+$refused; }$k reads $got, not $v"
            continue
        fi
        read_back="${read_back:+$read_back }$k=$got"
    done
    if [ -n "$refused" ]; then
        echo "$ME: REFUSED — the kernel does not hold the forge's ARP settings after ${apply:+applying }$DROP_IN: $refused. This host may still answer ARP for its LAN address on every interface (backlog 0258a5a3)." >&2
        run_summary_field arp_sysctl "REFUSED: $refused"
        exit 1
    fi
    if [ -n "$apply" ]; then
        echo "$ME: applied; read back $read_back"
        run_summary_field arp_sysctl "applied ($why); read back $read_back"
    else
        echo "$ME: kept $DROP_IN; read back $read_back"
        run_summary_field arp_sysctl "kept; read back $read_back"
    fi
}

case "${1:-}" in
    ensure) ensure ;;
    *) echo "usage: $0 ensure" >&2; exit 2 ;;
esac
