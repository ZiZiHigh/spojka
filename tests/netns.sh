#!/usr/bin/env bash
# Rootless network-namespace integration test for spojkad.
#
# Topology (all inside `unshare -rn`, host networking is never touched):
#   client ns: wlan5 10.10.1.2/24 --veth-- srv5 10.10.1.1/24 : server ns
#              wlan6 10.10.2.2/24 --veth-- srv6 10.10.2.1/24 : server ns
#   server ns: lo has 1.1.1.1/32 (simulated internet), TCP server on 1.1.1.1:18080
#   links are rate-limited with tc (tbf / netem).
#
# Usage: ./tests/netns.sh

set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [ -z "${SPOJKA_NETNS:-}" ]; then
    cargo build --quiet --manifest-path "$REPO/Cargo.toml" -p spojkad
    SPOJKA_NETNS=1 exec unshare -rn "$0" "$@"
fi

BIN="${SPOJKA_BIN:-$REPO/target/debug/spojkad}"
export SPOJKA_HEALTH_INTERVAL_MS=200
TMP="$(mktemp -d /tmp/spojka-netns-XXXXXX)"
SOCK="$TMP/run/spojka.sock"
CONF="$TMP/spojka.conf"
DAEMON_PID=""
SRV_PID=""
SRV_PY_PID=""
PASS=0

cleanup() {
    set +e
    [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null
    [ -n "$SRV_PY_PID" ] && kill "$SRV_PY_PID" 2>/dev/null
    [ -n "$SRV_PID" ] && kill "$SRV_PID" 2>/dev/null
    if command -v pkill >/dev/null 2>&1; then
        pkill -f "$TMP/server.py" 2>/dev/null
    fi
    rm -rf "$TMP"
}
trap cleanup EXIT

pass() { echo "PASS: $*"; PASS=$((PASS + 1)); }
fail() { echo "FAIL: $*" >&2; exit 1; }

expect_contains() { # haystack needle label
    if grep -qF -- "$2" <<<"$1"; then
        pass "$3"
    else
        fail "$3 (missing '$2' in: $1)"
    fi
}

expect_eq() { # actual expected label
    if [ "$1" = "$2" ]; then
        pass "$3"
    else
        fail "$3 (expected '$2', got '$1')"
    fi
}

ipc() { # command -> raw response line
    python3 - "$SOCK" "$1" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(3)
s.connect(sys.argv[1])
s.sendall((sys.argv[2] + "\n").encode())
data = b""
while not data.endswith(b"\n"):
    chunk = s.recv(4096)
    if not chunk:
        break
    data += chunk
sys.stdout.write(data.decode())
PY
}

wait_for_socket() {
    local i
    for ((i = 0; i < 50; i++)); do
        [ -S "$SOCK" ] && return 0
        sleep 0.1
    done
    return 1
}

wait_for_exit() { # pid iterations
    local pid="$1" i
    for ((i = 0; i < ${2:-80}; i++)); do
        kill -0 "$pid" 2>/dev/null || return 0
        sleep 0.1
    done
    return 1
}

wait_for_nft_has() { # needle label
    local needle="$1" label="$2" i out
    for ((i = 0; i < 80; i++)); do
        out="$(nft list table inet spojka 2>/dev/null || true)"
        if grep -qF -- "$needle" <<<"$out"; then
            pass "$label"
            return 0
        fi
        sleep 0.1
    done
    fail "$label (nft: $out)"
}

wait_for_nft_without() { # needle label
    local needle="$1" label="$2" i out
    for ((i = 0; i < 80; i++)); do
        out="$(nft list table inet spojka 2>/dev/null || true)"
        if [ -n "$out" ] && ! grep -qF -- "$needle" <<<"$out"; then
            pass "$label"
            return 0
        fi
        sleep 0.1
    done
    fail "$label (nft: $out)"
}

wait_for_nft_gone() { # label
    local label="$1" i
    for ((i = 0; i < 80; i++)); do
        if ! nft list table inet spojka >/dev/null 2>&1; then
            pass "$label"
            return 0
        fi
        sleep 0.1
    done
    fail "$label (nft table still exists)"
}

wait_for_log_lines() { # file count
    local file="$1" want="$2" i count
    for ((i = 0; i < 50; i++)); do
        count=0
        [ -f "$file" ] && count="$(wc -l < "$file")"
        [ "$count" -ge "$want" ] && return 0
        sleep 0.1
    done
    return 1
}

# --- original sysctls (for restore verification) ---------------------------
ORIG_RP_ALL="$(cat /proc/sys/net/ipv4/conf/all/rp_filter)"
ORIG_RP_DEF="$(cat /proc/sys/net/ipv4/conf/default/rp_filter)"
ORIG_SVM="$(cat /proc/sys/net/ipv4/conf/all/src_valid_mark)"

assert_active() {
    local rules nft_out r101 r102
    rules="$(ip rule show)"
    expect_contains "$rules" "fwmark 0x101 lookup 101" "ip rule for wifi mark"
    expect_contains "$rules" "fwmark 0x102 lookup 102" "ip rule for mobile mark"
    expect_contains "$rules" "fwmark 0x53500001 lookup 101" "ip rule for wifi health mark"
    expect_contains "$rules" "fwmark 0x53500002 lookup 102" "ip rule for mobile health mark"

    r101="$(ip route show table 101)"
    r102="$(ip route show table 102)"
    expect_contains "$r101" "default via 10.10.1.1 dev wlan5" "table 101 default via wlan5"
    expect_contains "$r101" "10.10.1.0/24 dev wlan5 scope link" "table 101 connected subnet"
    expect_contains "$r102" "default via 10.10.2.1 dev wlan6" "table 102 default via wlan6"
    expect_contains "$r102" "10.10.2.0/24 dev wlan6 scope link" "table 102 connected subnet"

    nft_out="$(nft list table inet spojka)"
    expect_contains "$nft_out" "type mark : mark" "nft map marks exists"
    expect_contains "$nft_out" "numgen inc mod 100" "nft weighted numgen"
    expect_contains "$nft_out" "type route hook output priority mangle" "nft output route chain"
    expect_contains "$nft_out" "type filter hook prerouting priority mangle" "nft prerouting chain"
    expect_contains "$nft_out" "type nat hook postrouting priority srcnat" "nft postrouting chain"
    expect_contains "$nft_out" "iifname \"wlan5\"" "nft incoming mark wlan5"
    expect_contains "$nft_out" "iifname \"wlan6\"" "nft incoming mark wlan6"
    expect_contains "$nft_out" "masquerade" "nft masquerade"
    expect_contains "$nft_out" "reject" "nft ipv6 reject"
    expect_contains "$nft_out" "meta mark !=" "nft preserves existing marks"

    expect_eq "$(cat /proc/sys/net/ipv4/conf/all/rp_filter)" "2" "sysctl all.rp_filter=2"
    expect_eq "$(cat /proc/sys/net/ipv4/conf/default/rp_filter)" "2" "sysctl default.rp_filter=2"
    expect_eq "$(cat /proc/sys/net/ipv4/conf/all/src_valid_mark)" "1" "sysctl src_valid_mark=1"
}

assert_clean() {
    local rules r101 r102
    rules="$(ip rule show)"
    if grep -qE 'fwmark 0x(101|102|53500001|53500002)' <<<"$rules"; then
        fail "leftover ip rule: $rules"
    fi
    pass "no Spojka ip rules"

    r101="$(ip route show table 101)"
    r102="$(ip route show table 102)"
    expect_eq "$r101" "" "table 101 flushed"
    expect_eq "$r102" "" "table 102 flushed"

    if nft list table inet spojka >/dev/null 2>&1; then
        fail "nft table inet spojka still exists"
    fi
    pass "nft table inet spojka removed"

    expect_eq "$(cat /proc/sys/net/ipv4/conf/all/rp_filter)" "$ORIG_RP_ALL" "restored all.rp_filter"
    expect_eq "$(cat /proc/sys/net/ipv4/conf/default/rp_filter)" "$ORIG_RP_DEF" "restored default.rp_filter"
    expect_eq "$(cat /proc/sys/net/ipv4/conf/all/src_valid_mark)" "$ORIG_SVM" "restored src_valid_mark"
}

# --- server namespace -------------------------------------------------------
unshare -n sleep 300 &
SRV_PID=$!
sleep 0.2

ip link add wlan5 type veth peer name srv5
ip link add wlan6 type veth peer name srv6
ip link set srv5 netns "$SRV_PID"
ip link set srv6 netns "$SRV_PID"

ip addr add 10.10.1.2/24 dev wlan5
ip addr add 10.10.2.2/24 dev wlan6
ip link set wlan5 up
ip link set wlan6 up
# Like systemd-networkd on the real host: a main-table default route must
# exist, because netfilter's output hook runs only after the first route
# lookup. Spojka then marks the packet and reroutes it via table 101/102.
ip route add default via 10.10.1.1 dev wlan5 metric 600

# Two rate-limited fake links.
tc qdisc add dev wlan5 root tbf rate 100mbit burst 32kbit latency 400ms
tc qdisc add dev wlan6 root netem rate 100mbit delay 5ms
expect_contains "$(tc qdisc show dev wlan5)" "tbf" "tc tbf on wlan5"
expect_contains "$(tc qdisc show dev wlan6)" "netem" "tc netem on wlan6"

nsenter -t "$SRV_PID" -n bash -c '
set -e
ip link set lo up
ip link set srv5 up
ip link set srv6 up
ip addr add 10.10.1.1/24 dev srv5
ip addr add 10.10.2.1/24 dev srv6
ip addr add 1.1.1.1/32 dev lo
ip addr add 8.8.8.8/32 dev lo
'

cat > "$TMP/server.py" <<'PY'
import socket, sys, threading, time
log = open(sys.argv[1], "a", buffering=1)

def handle(c, addr):
    log.write(addr[0] + "\n")
    try:
        data = c.recv(64)
        if data == b"hold":
            time.sleep(3)
    except OSError:
        pass
    try:
        c.close()
    except OSError:
        pass

def health(c, addr):
    try:
        c.close()
    except OSError:
        pass

def listen(addr, port, handler):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((addr, port))
    srv.listen(256)
    def loop():
        while True:
            c, peer = srv.accept()
            threading.Thread(target=handler, args=(c, peer), daemon=True).start()
    threading.Thread(target=loop, daemon=True).start()

listen("1.1.1.1", 18080, handle)
listen("0.0.0.0", 443, health)
while True:
    time.sleep(3600)
PY

cat > "$TMP/clients.py" <<'PY'
import concurrent.futures, socket, sys
n = int(sys.argv[1])
def one(_):
    s = socket.create_connection(("1.1.1.1", 18080), timeout=5)
    s.sendall(b"x")
    s.close()
with concurrent.futures.ThreadPoolExecutor(max_workers=n) as ex:
    list(ex.map(one, range(n)))
PY

# Opens one connection to 1.1.1.1:18080 and waits to be closed by the server
# (3 s) or killed by spojkad (quickly prints "killed").
cat > "$TMP/hold_client.py" <<'PY'
import socket, time
s = socket.create_connection(("1.1.1.1", 18080), timeout=5)
s.sendall(b"hold")
s.settimeout(2.5)
start = time.monotonic()
try:
    data = s.recv(16)
    elapsed = time.monotonic() - start
    print("killed" if elapsed < 1.5 else "finished")
except socket.timeout:
    print("timeout")
except OSError:
    print("killed")
PY

nsenter -t "$SRV_PID" -n python3 "$TMP/server.py" "$TMP/conns.log" >/dev/null 2>&1 &
SRV_PY_PID=$!
for _ in $(seq 1 30); do
    nsenter -t "$SRV_PID" -n ss -ltn 2>/dev/null | grep -q '1.1.1.1:18080' && break
    sleep 0.1
done
pass "test TCP server listening on 1.1.1.1:18080"
for _ in $(seq 1 30); do
    nsenter -t "$SRV_PID" -n ss -ltn 2>/dev/null | grep -q ':443 ' && break
    sleep 0.1
done
pass "health TCP server listening on :443"

cat > "$CONF" <<'EOF'
# netns test config
wifi_iface = wlan5
wifi_gateway = 10.10.1.1
wifi_subnet = 10.10.1.2/24
wifi_weight = 50

mobile_iface = wlan6
mobile_gateway = 10.10.2.1
mobile_subnet = 10.10.2.2/24
mobile_weight = 50

reject_ipv6 = true
EOF

# --- daemon: startup applies rules -----------------------------------------
"$BIN" --config "$CONF" --run-dir "$TMP/run" --socket "$SOCK" >"$TMP/daemon.log" 2>&1 &
DAEMON_PID=$!
wait_for_socket || fail "spojkad did not create socket: $(cat "$TMP/daemon.log")"
pass "daemon created socket"
expect_eq "$(stat -c '%a' "$SOCK")" "660" "socket mode is 0660"
rss="$(awk '/VmRSS/{print $2}' "/proc/$DAEMON_PID/status" 2>/dev/null || echo 0)"
echo "INFO: spojkad RSS = ${rss} kB"
assert_active

# --- routing per mark and health marks --------------------------------------
route101="$(ip route get 1.1.1.1 mark 0x101)"
route102="$(ip route get 1.1.1.1 mark 0x102)"
expect_contains "$route101" "dev wlan5" "mark 0x101 routes via wlan5"
expect_contains "$route101" "src 10.10.1.2" "mark 0x101 source is wlan5 address"
expect_contains "$route102" "dev wlan6" "mark 0x102 routes via wlan6"
expect_contains "$route102" "src 10.10.2.2" "mark 0x102 source is wlan6 address"
expect_contains "$(ip route get 1.1.1.1 mark 0x53500001)" "dev wlan5" "wifi health mark routes via wlan5"
expect_contains "$(ip route get 1.1.1.1 mark 0x53500002)" "dev wlan6" "mobile health mark routes via wlan6"

# --- socket IPC -------------------------------------------------------------
status="$(ipc status)"
expect_contains "$status" '"ok":true' "status ok"
expect_contains "$status" '"enabled":true' "status enabled"
expect_contains "$status" '"iface":"wlan5"' "status lists wlan5"
expect_contains "$status" '"iface":"wlan6"' "status lists wlan6"
expect_contains "$status" '"table":101' "status lists table 101"
expect_contains "$status" '"mark":"0x101"' "status lists mark 0x101"
expect_contains "$status" '"reject_ipv6":true' "status lists reject_ipv6"
bad="$(ipc "on; rm -rf /")"
expect_contains "$bad" '"ok":false' "unknown/injected command rejected"
expect_contains "$bad" "unknown command" "rejection reason is unknown command"

# --- traffic distribution across both links ---------------------------------
python3 "$TMP/clients.py" 30
wait_for_log_lines "$TMP/conns.log" 30 || fail "server did not accept 30 connections"
total="$(wc -l < "$TMP/conns.log")"
wifi_count="$(grep -c '^10\.10\.1\.2$' "$TMP/conns.log" || true)"
mobile_count="$(grep -c '^10\.10\.2\.2$' "$TMP/conns.log" || true)"
expect_eq "$total" "30" "30 test connections accepted"
expect_eq "$wifi_count" "15" "30 connections split evenly to wifi (wifi=15 mobile=15)"
expect_eq "$mobile_count" "15" "30 connections split evenly to mobile (wifi=15 mobile=15)"
# Even 4 connections (aria2c -x4 style) must alternate 2/2, not all on one link.
: > "$TMP/conns.log"
python3 "$TMP/clients.py" 4
wait_for_log_lines "$TMP/conns.log" 4 || fail "server did not accept 4 connections"
expect_eq "$(grep -c '^10\.10\.1\.2$' "$TMP/conns.log" || true)" "2" "4 connections alternate 2/2 (wifi)"
expect_eq "$(grep -c '^10\.10\.2\.2$' "$TMP/conns.log" || true)" "2" "4 connections alternate 2/2 (mobile)"

# --- external flush of our rules/routes (systemd-networkd style) -------------
ip rule del priority 1101
for ((i = 0; i < 50; i++)); do
    grep -qF 'fwmark 0x101 lookup 101' <<<"$(ip rule show)" && break
    sleep 0.1
done
expect_contains "$(ip rule show)" "fwmark 0x101 lookup 101" "removed ip rule is re-asserted"
expect_eq "$(ip rule show | grep -cF 'fwmark 0x101 lookup 101')" "1" "re-asserted ip rule is not duplicated"
ip route del default via 10.10.1.1 dev wlan5 table 101
for ((i = 0; i < 50; i++)); do
    grep -qF 'default via 10.10.1.1' <<<"$(ip route show table 101)" && break
    sleep 0.1
done
expect_contains "$(ip route show table 101)" "default via 10.10.1.1 dev wlan5" "removed table route is re-asserted"

# --- health failover: mobile loss -> wifi only, then recovery ----------------
# Keep a few connections open so failover has something to kill.
python3 - <<'PY' &
import socket, time
socks = []
for _ in range(4):
    try:
        s = socket.create_connection(("1.1.1.1", 18080), timeout=5)
        s.sendall(b"hold")
        socks.append(s)
    except OSError:
        pass
time.sleep(2)
PY
HOLD_PID=$!
sleep 0.2

tc qdisc replace dev wlan6 root netem loss 100%
wait_for_nft_without "numgen inc mod 100" "mobile failure switches nft to wifi only"
expect_contains "$(ipc status)" '"state":"failed"' "status reports failed link"
expect_contains "$(nft list table inet spojka)" 'oifname "wlan5" meta mark 0x00000101 masquerade' "wifi masquerade remains"
rules="$(ip rule show)"
expect_contains "$rules" "fwmark 0x53500002 lookup 102" "failed link keeps health rule for recovery"
expect_contains "$(ip route show table 102)" "default via 10.10.2.1 dev wlan6" "failed link keeps route for probes"
: > "$TMP/conns.log"
python3 "$TMP/clients.py" 10
wait_for_log_lines "$TMP/conns.log" 10 || fail "server did not accept 10 connections after failover"
expect_eq "$(grep -c '^10\.10\.1\.2$' "$TMP/conns.log" || true)" "10" "all new connections go via wifi while mobile is down"
sleep 0.2
expect_contains "$(cat "$TMP/daemon.log")" "killing" "failover killed stuck connections"
wait "$HOLD_PID" || true

tc qdisc replace dev wlan6 root netem rate 100mbit delay 5ms
wait_for_nft_has "numgen inc mod 100" "mobile recovery restores both links"
expect_contains "$(cat "$TMP/daemon.log")" "link mobile is back" "recovery logged"
assert_active

# --- interface disappears -> immediate removal, returns after 5 successes ---
ip link set wlan6 down
wait_for_nft_without "numgen inc mod 100" "interface down removes mobile link immediately"
expect_contains "$(ipc status)" '"iface":null' "status shows mobile interface absent"
if grep -qF 'fwmark 0x102 lookup 102' <<<"$(ip rule show)"; then
    fail "ip rule left for absent interface"
fi
pass "ip rule removed for absent interface"
expect_eq "$(ip route show table 102)" "" "table 102 flushed for absent interface"
ip link set wlan6 up
wait_for_nft_has "numgen inc mod 100" "interface up restores mobile after 5 health checks"
assert_active

# --- both links unhealthy: stop marking, keep probes, then recover ----------
tc qdisc replace dev wlan5 root netem loss 100%
tc qdisc replace dev wlan6 root netem loss 100%
wait_for_nft_gone "both links failing removes nft table (system fallback)"
status="$(ipc status)"
expect_contains "$status" '"applied":false' "status reports not applied when no link is healthy"
expect_contains "$status" '"state":"failed"' "status reports failed links"
expect_contains "$(ip rule show)" "fwmark 0x53500001 lookup 101" "health rule kept while both links fail"
expect_eq "$(cat /proc/sys/net/ipv4/conf/all/rp_filter)" "2" "sysctl kept while probing failed links"
tc qdisc replace dev wlan5 root tbf rate 100mbit burst 32kbit latency 400ms
tc qdisc replace dev wlan6 root netem rate 100mbit delay 5ms
wait_for_nft_has "numgen inc mod 100" "both links recover and nft returns"
expect_contains "$(ipc status)" '"applied":true' "status applied after recovery"
assert_active

# --- off cleans everything, on re-applies -----------------------------------
reply="$(ipc off)"
expect_contains "$reply" '"result":"off"' "off command acknowledged"
sleep 0.5
assert_clean
expect_contains "$(ipc status)" '"enabled":false' "status disabled after off"

# A connection opened while Spojka was off has no ct mark and would stay on
# the system default route forever; enabling must kill it so it reconnects.
python3 "$TMP/hold_client.py" > "$TMP/pre_on.log" 2>&1 &
PRE_ON_PID=$!
sleep 0.3
reply="$(ipc on)"
expect_contains "$reply" '"result":"on"' "on command acknowledged"
expect_contains "$(ipc status)" '"enabled":true' "status enabled after on"
wait "$PRE_ON_PID" || true
if grep -q '^killed$' "$TMP/pre_on.log"; then
    pass "unmarked connection was killed when Spojka became active"
else
    fail "unmarked connection survived activation: $(cat "$TMP/pre_on.log")"
fi
expect_contains "$(cat "$TMP/daemon.log")" "unmarked connection" "activation killed unmarked connections"
assert_active

# --- modes: backup, wifi only, mobile only ---------------------------------
reply="$(ipc "mode backup")"
expect_contains "$reply" '"result":"mode backup"' "mode backup acknowledged"
wait_for_nft_without "numgen inc mod 100" "backup mode uses only wifi while wifi is up"
expect_contains "$(ipc status)" '"mode":"backup"' "status reports backup mode"
if grep -qF 'oifname "wlan6"' <<<"$(nft list table inet spojka)"; then
    fail "backup mode should not route mobile while wifi is healthy"
fi
pass "backup mode nft references only wifi"
: > "$TMP/conns.log"
python3 "$TMP/clients.py" 6
wait_for_log_lines "$TMP/conns.log" 6 || fail "backup mode connections failed"
expect_eq "$(grep -c '^10\.10\.1\.2$' "$TMP/conns.log" || true)" "6" "backup mode sends new connections via wifi"

tc qdisc replace dev wlan5 root netem loss 100%
wait_for_nft_has 'oifname "wlan6" meta mark 0x00000102 masquerade' "backup mode fails over to mobile when wifi dies"
: > "$TMP/conns.log"
python3 "$TMP/clients.py" 6
wait_for_log_lines "$TMP/conns.log" 6 || fail "backup failover connections failed"
expect_eq "$(grep -c '^10\.10\.2\.2$' "$TMP/conns.log" || true)" "6" "backup failover sends new connections via mobile"
tc qdisc replace dev wlan5 root tbf rate 100mbit burst 32kbit latency 400ms
wait_for_nft_has 'oifname "wlan5" meta mark 0x00000101 masquerade' "backup mode returns to wifi after recovery"

reply="$(ipc "mode wifi")"
expect_contains "$reply" '"result":"mode wifi"' "mode wifi acknowledged"
wait_for_nft_without "numgen inc mod 100" "wifi-only mode drops weighted map"
expect_contains "$(ipc status)" '"mode":"wifi"' "status reports wifi mode"
if grep -qF 'oifname "wlan6"' <<<"$(nft list table inet spojka)"; then
    fail "wifi-only mode still routes mobile"
fi
pass "wifi-only mode nft references only wifi"

reply="$(ipc "mode mobile")"
expect_contains "$reply" '"result":"mode mobile"' "mode mobile acknowledged"
wait_for_nft_has 'oifname "wlan6" meta mark 0x00000102 masquerade' "mobile-only mode routes mobile"
expect_contains "$(ipc status)" '"mode":"mobile"' "status reports mobile mode"
: > "$TMP/conns.log"
python3 "$TMP/clients.py" 6
wait_for_log_lines "$TMP/conns.log" 6 || fail "mobile-only connections failed"
expect_eq "$(grep -c '^10\.10\.2\.2$' "$TMP/conns.log" || true)" "6" "mobile-only mode sends all connections via mobile"

reply="$(ipc "mode both")"
expect_contains "$reply" '"result":"mode both"' "mode both acknowledged"
wait_for_nft_has "numgen inc mod 100" "mode both restores weighted nft"
assert_active

# --- leave on wifi/mobile (Odpojit dialog) and system fallback --------------
reply="$(ipc "leave wifi")"
expect_contains "$reply" '"result":"left on wifi"' "leave wifi acknowledged"
status="$(ipc status)"
expect_contains "$status" '"enabled":false' "leave disables Spojka"
expect_contains "$status" '"leave":"wifi"' "status reports preferred wifi"
assert_clean
expect_contains "$(ip route show default)" "default via 10.10.1.1 dev wlan5 metric 5" "temporary preferred route via wlan5 metric 5"
expect_contains "$(ip route get 1.1.1.1)" "dev wlan5" "system routing prefers wifi after leave"
expect_contains "$(cat "$TMP/run/leave")" "wlan5 10.10.1.1" "leave route recorded in run dir"

reply="$(ipc "leave mobile")"
expect_contains "$reply" '"result":"left on mobile"' "leave mobile acknowledged"
status="$(ipc status)"
expect_contains "$status" '"leave":"mobile"' "status reports preferred mobile"
assert_clean
if ip route show default | grep -q 'dev wlan5 metric 5'; then
    fail "old preferred wifi route left behind"
fi
pass "old preferred route removed on leave mobile"
expect_contains "$(ip route show default)" "default via 10.10.2.1 dev wlan6 metric 5" "temporary preferred route via wlan6 metric 5"
expect_contains "$(ip route get 1.1.1.1)" "dev wlan6" "system routing prefers mobile after leave"

ip link set wlan6 down
for _ in $(seq 1 50); do
    ip route show default | grep -q 'metric 5' || break
    sleep 0.1
done
if ip route show default | grep -q 'metric 5'; then
    fail "preferred route not removed after chosen link disappeared"
fi
pass "preferred route removed when chosen link disappears"
status="$(ipc status)"
expect_contains "$status" '"leave":null' "status clears leave after link disappearance"
if [ -e "$TMP/run/leave" ]; then
    fail "leave file still exists after link disappearance"
fi
pass "leave file removed after link disappearance"
ip link set wlan6 up
for _ in $(seq 1 50); do
    grep -qF '"iface":"wlan6"' <<<"$(ipc status)" && break
    sleep 0.1
done
if ip route show default | grep -q 'metric 5'; then
    fail "preferred route re-added after link returned without leave"
fi
pass "link return does not re-add preferred route after leave was cleared"

reply="$(ipc "mode both")"
expect_contains "$reply" '"result":"mode both"' "mode both reactivates after leave"
assert_active
reply="$(ipc "leave system")"
expect_contains "$reply" '"result":"left to system"' "leave system acknowledged"
status="$(ipc status)"
expect_contains "$status" '"leave":null' "status has no preferred link after leave system"
assert_clean
if ip route show default | grep -q 'metric 5'; then
    fail "preferred route left after leave system"
fi
pass "leave system leaves no preferred route"
reply="$(ipc "on")"
expect_contains "$reply" '"result":"on"' "on after leave acknowledged"
assert_active

# --- SIGTERM cleans up ------------------------------------------------------
kill -TERM "$DAEMON_PID"
wait_for_exit "$DAEMON_PID" || fail "daemon did not exit on SIGTERM"
wait "$DAEMON_PID" || true
DAEMON_PID=""
assert_clean

# --- --test 2 auto-restores after timeout -----------------------------------
"$BIN" --config "$CONF" --run-dir "$TMP/run" --socket "$SOCK" --test 2 >"$TMP/daemon-test.log" 2>&1 &
DAEMON_PID=$!
wait_for_socket || fail "--test daemon did not start: $(cat "$TMP/daemon-test.log")"
status="$(ipc status)"
expect_contains "$status" '"enabled":true' "--test daemon is active"
if ! wait_for_exit "$DAEMON_PID" 100; then
    fail "--test daemon did not exit after timeout"
fi
wait "$DAEMON_PID" || true
DAEMON_PID=""
assert_clean
if [ -S "$SOCK" ]; then
    fail "socket not removed after --test"
fi
pass "socket removed after --test"

# --- crash (+ leftover rules) then --cleanup --------------------------------
"$BIN" --config "$CONF" --run-dir "$TMP/run" --socket "$SOCK" >"$TMP/daemon-crash.log" 2>&1 &
DAEMON_PID=$!
wait_for_socket || fail "daemon did not start for crash test"
kill -9 "$DAEMON_PID"
wait "$DAEMON_PID" 2>/dev/null || true
DAEMON_PID=""
if ! nft list table inet spojka >/dev/null 2>&1; then
    fail "expected leftover nft table after SIGKILL"
fi
pass "SIGKILL leaves rules behind (to be cleaned by --cleanup/ExecStopPost)"
"$BIN" --cleanup --run-dir "$TMP/run" --socket "$SOCK"
assert_clean
if [ -e "$SOCK" ] || [ -d "$TMP/run" ]; then
    fail "--cleanup left socket or run dir"
fi
pass "--cleanup removed socket and run dir"

# --- changed wlan number: static config follows its gateway -----------------
cat > "$TMP/swapped.conf" <<'EOF'
wifi_iface = wlan99
wifi_gateway = 10.10.1.1
wifi_weight = 50
EOF
"$BIN" --config "$TMP/swapped.conf" --run-dir "$TMP/run" --socket "$SOCK" >"$TMP/daemon-swapped.log" 2>&1 &
DAEMON_PID=$!
wait_for_socket || fail "swapped-iface daemon did not start: $(cat "$TMP/daemon-swapped.log")"
status="$(ipc status)"
expect_contains "$status" '"iface":"wlan5"' "changed wlan number falls back to configured gateway"
expect_contains "$status" '"gateway":"10.10.1.1"' "swapped config keeps configured gateway"
expect_contains "$(ip route show table 101)" "default via 10.10.1.1 dev wlan5" "table 101 uses observed adapter wlan5"
kill -TERM "$DAEMON_PID"
wait_for_exit "$DAEMON_PID" || fail "swapped-iface daemon did not exit on SIGTERM"
wait "$DAEMON_PID" || true
DAEMON_PID=""
assert_clean

echo
echo "All $PASS checks passed."
