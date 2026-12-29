#!/usr/bin/env bash
# Emergency cleanup: remove every Spojka change and restore plain networking.
# Must work without internet access.
#
# Usage: sudo ./scripts/rescue.sh

set -u

if [ "$(id -u)" -ne 0 ]; then
    echo "rescue.sh must run as root: sudo $0" >&2
    exit 1
fi

log() {
    echo "rescue: $*"
}

# 1. Stop the daemon if it is installed/running. Ignore missing/frozen unit.
systemctl stop spojkad.service 2>/dev/null || true

# 2. Remove nftables table (name fixed by spojka-core::rules::NFT_TABLE).
if nft delete table inet spojka 2>/dev/null; then
    log "removed nft table inet spojka"
fi

# 3. Remove policy-routing rules by priority (see docs/ARCHITECTURE.md).
#    Priorities: 1101/1102 link marks, 2101/2102 health-check marks.
delete_rules() {
    local family="$1"
    local pref
    for pref in "$@"; do
        while ip "$family" rule del priority "$pref" 2>/dev/null; do
            log "deleted $family rule priority $pref"
        done
    done
}

delete_rules -4 1101 1102 2101 2102
delete_rules -6 1101 1102 2101 2102

# 4. Flush per-link routing tables.
for table in 101 102; do
    ip -4 route flush table "$table" 2>/dev/null || true
    ip -6 route flush table "$table" 2>/dev/null || true
done

# 5. Restore original sysctl values saved by spojkad in /run/spojka/sysctl/.
#    File name is the dotted key, content is the original value.
if [ -d /run/spojka/sysctl ]; then
    for saved in /run/spojka/sysctl/*; do
        [ -f "$saved" ] || continue
        key="$(basename "$saved")"
        value="$(cat "$saved")"
        path="/proc/sys/${key//.//}"
        if [ -w "$path" ]; then
            printf '%s\n' "$value" > "$path" 2>/dev/null || true
            log "restored sysctl $key = $value"
        fi
    done
fi

# 5b. Remove the temporary preferred default route from "leave on Wi-Fi/mobile"
#     (metric 5 mirrors spojkad::apply::LEAVE_METRIC).
if [ -f /run/spojka/leave ]; then
    read -r iface gw < /run/spojka/leave || true
    if [ -n "${iface:-}" ] && [ -n "${gw:-}" ]; then
        if ip -4 route del default via "$gw" dev "$iface" metric 5 2>/dev/null; then
            log "removed preferred route via $gw dev $iface (metric 5)"
        fi
    fi
fi

# 6. Drop runtime state (socket, saved values, lock files).
rm -rf /run/spojka

# 7. Restart Wi-Fi manager and DHCP client (systemd-networkd).
#    No internet is needed for this.
systemctl restart iwd.service 2>/dev/null || true
systemctl restart systemd-networkd.service 2>/dev/null || true

log "done. Verify with: ip rule; ip route; nft list ruleset"
