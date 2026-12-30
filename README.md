# Spojka

**Experimental project.** Spojka joins two internet links (home Wi-Fi + mobile
data / USB tethering) on Arch Linux with XFCE. It does not bond packets in the
kernel and does not need any remote server — it balances traffic **per
connection** using policy routing and nftables.

> ⚠️ **Warning: this is an experiment, not a finished product.** It works on
> my machine (Arch + XFCE + `iwd` + `systemd-networkd`), but it still needs a
> lot of testing, fixes and polish. It can break your network — that is why
> `spojka-rescue` exists (see [When things go wrong](#when-things-go-wrong)).
> If something does not work, open an issue; real-world reports from other
> hardware and networks are the most valuable thing right now.

> 🤖 **100% vibe-coded.** The idea, design, hardware choices and testing are
> mine. The code was written by DeepSeek (AI) under my direction. Treat it
> accordingly: it is an experiment, not production software, and it still has
> plenty of rough edges and unfinished parts.

## Screenshots

| Dark theme | Light theme |
|---|---|
| ![Spojka GUI, dark theme](docs/assets/gui-dark.png)

The GUI shows both links, their latency, current rates, total usage, and
supports live language switching (**CZ / EN / DE**); the tray icon in XFCE
can switch modes, change language, and send notifications.

## Why this exists

At home I have Wi-Fi that is fine for everyday stuff, but downloading big
files (models, updates, ISOs…) is painful. Mobile data over USB tethering is
often faster or "cheaper" per gigabyte, but using only mobile all the time is
impractical too. I wanted to download over both links at once — without
renting a VPS and without a complicated VPN bonding setup.

The idea: why solve it per packet when you can solve it per connection? Every
new TCP connection picks one link, the next connection picks the other one.
For `aria2c -x4`, torrents (lots of peer connections) or Steam (multiple
parallel downloads) this works surprisingly well. I called it **Spojka**
(Czech for "connection" / "link") because it joins two links together.

The whole development, including mistakes, dead ends and fixes, is in
[docs/DEVLOG.md](docs/DEVLOG.md) (Czech). It is not marketing; it is a diary.

## What it does (and does not do)

- Two links: **Wi-Fi** (via `iwd`, SSID is read-only) and **mobile** (USB
  tethering via `rndis_host` / `cdc_ncm` / `cdc_ether` / `ipheth`, or a phone
  hotspot on a second Wi-Fi adapter).
- Every new connection gets a mark for one link and stays on that link for
  its lifetime. The order is deterministic and interleaved, so even a small
  batch of connections is split (4 connections → 2+2, 8 → 4+4, 30 → 15+15).
- Health checks every 3 s; when a link dies, new connections use the live
  link and stuck connections on the dead link are killed. When the link comes
  back, it returns automatically.
- Modes `both`, `backup`, `wifi`, `mobile`; CLI `spojka`, Slint GUI and XFCE
  tray icon with notifications and live language switching (Czech, English,
  German via `rust-i18n`), plus `spojka-rescue` to clean up the network.
- **It cannot** split a single TCP connection across two links (that would
  need VPN/VPS bonding). One video stream, one file without range support, or
  one slow connection stays on one link.
- **IPv6 is rejected while Spojka is active** (so apps fall back to IPv4).
- IPv4 only, Arch + XFCE + `iwd` + `systemd-networkd` only so far; IPv6-only
  networks and captive portals are not handled yet.

## Downloading: torrents, Steam, aria2c

Rule number one: **after connecting the second link, wait ~15 s** (until 5
healthy health checks pass) and check:

```bash
spojka status
# or the GUI: spojka --show
```

Both links must be `active` and `applied: true`. If one is `failed` or
`absent`, Spojka only uses the other one. Connections opened **before**
Spojka was activated are killed on activation, but connections opened while
only one link was healthy stay on that link — so restart your download/client
after the state changes.

### aria2c

```bash
aria2c -d /where/to/save -i list.txt -c -j1 -x4 -s4 -k1M \
  --file-allocation=none --auto-file-renaming=false \
  --auto-save-interval=10 --max-tries=0 --retry-wait=5
```

- `-x4 -s4` = 4 connections per file → typically 2 Wi-Fi + 2 mobile.
- Want more parallel connections? `-x8 -s8` → roughly 4+4 (or `-x16 -s16`).
- The server must support HTTP Range (`Accept-Ranges: bytes`) and the file
  must be at least `-k` big so it can be split into segments. If the server
  does not support ranges, `aria2c` downloads over a single connection and
  only one link is used.
- The faster link finishes more bytes, so the **data ratio** will not be
  50/50 even with 2+2 connections. That is normal.
- With `-c` and large files, `--max-tries=0 --retry-wait=5` helps the
  download survive a link failure.

### Torrents (qBittorrent / Transmission / …)

This is the easiest case: torrents open **many connections to different
peers**, and every new connection picks a link, so traffic spreads on its own.

One qBittorrent setting matters: libtorrent binds its uTP/UDP sockets to
individual interfaces (`SO_BINDTODEVICE`), so those sockets ignore the fwmark
and almost all traffic can end up on one link. Set
**Preferences → Connection → Peer connection protocol** to **TCP** (not
"TCP and μTP") and restart qBittorrent. TCP connections are not pinned to a
device and balance across both links normally.

Things to keep in mind:
- Balancing is per connection, not exactly 50/50 of bytes — it depends on how
  many peers you have and how fast they are.
- Port forwarding / incoming connections works only on one WAN (one
  interface), so you will not be reachable via both links the same way when
  seeding.
- Trackers and DHT see two different public IP addresses; usually that is
  fine, but some trackers/clients may get confused.
- Want torrents mostly on one link and the rest on the other? That is not
  simple today; you can change weights (`wifi_weight`, `mobile_weight`) or use
  `wifi`/`mobile` mode (per-app routing is future work).

### Steam

Steam downloads from CDNs over several parallel connections, so it usually
spreads across both links automatically. If Steam sticks to a single link:

1. Check that both links are `active` (see above).
2. Pause and resume the download (or restart Steam) — new connections will get
   the split mark.
3. If Steam still uses one long connection (HTTP/2 multiplexing etc.), it
   stays on one link. Spojka cannot fix that at the connection level.

### Everything else

Normal browsing, updates and apps work as usual — every new connection is
assigned to one link. Local networks (192.168.x.x, 10.x.x.x, loopback) always
go through the system `main` table. IPv6 is rejected while Spojka is active,
so applications need an IPv4 fallback.

## Real-world test results

Measured on the host (Wi-Fi `wlan7` + USB tethering `enp0s18f2u4`, both
`active`) while downloading real files:

| Client | What was running | Wi-Fi RX | Mobile RX | Notes |
|---|---|---|---|---|
| `aria2c -x4 -s4` | one Hugging Face file | 52.3 MB | 32.2 MB | 60 s, both links busy |
| qBittorrent 5.3.1, TCP only | torrent, 120 s | 31.0 MB | 12.3 MB | ~360 KB/s, 69 TCP flows split 35/34 |
| qBittorrent 5.3.1, TCP + μTP | torrent, 120 s | 14.9 MB | 3.5 MB | uTP sockets pinned to device, ~81/19 |
| Steam | Stumble Guys update | ~1.0 MB/s | ~0.35 MB/s | 26 HTTPS connections split 20/6 |

Two things that look alarming but are normal:
- `ss -tp` may show every Steam socket with the **mobile** local IP even when
  the traffic actually leaves over Wi-Fi. The source IP is picked from the
  `main` table at `connect()` time, then nftables marks the connection and
  masquerade rewrites the source to the real egress link. Traffic counters on
  both interfaces show the split. The exception is sockets explicitly bound to
  a device (`SO_BINDTODEVICE`, e.g. qBittorrent's uTP sockets): those always
  leave via the bound device regardless of fwmark.
- A single long-lived connection (one speed test, one video stream, one
  un-ranged download) always uses one link. Only apps that open multiple
  connections (Steam, torrents, aria2c `-x4`, browsers) get both.

During heavy downloads a busy link can lose a SYN packet; Linux retries it
after ~1 s. The health probe timeout is 2.5 s, so a busy link is not falsely
declared dead (earlier 1 s timeout occasionally killed all connections on the
mobile link during Steam/qBittorrent downloads).

## How it works (in plain words)

There are three small building blocks in the kernel:

1. **Two routing tables** — `101` for Wi-Fi, `102` for mobile. Each has a
   default route via that link and its subnet.
2. **`ip rule` by fwmark** — `fwmark 0x101 lookup 101`,
   `fwmark 0x102 lookup 102`. A packet marked 0x101 always leaves via Wi-Fi,
   a packet marked 0x102 via mobile.
3. **nftables** — when a new connection is created (`ct state new`), it sets
   `ct mark` from an interleaved map (`numgen inc mod 100 map @marks`). The
   rest of the connection inherits the mark. Health checks have their own
   marks (0x53500001/2) and their own `ip rule`, so failures do not confuse
   them.

The `spojkad` daemon (root, with capabilities) watches interfaces via netlink
and the `iwd` D-Bus (read-only only), runs a health check every 3 s (TCP to
`1.1.1.1:443` and `8.8.8.8:443`, socket bound to the link and a health mark)
and switches the nft table and rules based on state. When a link fails it
kills its connections via conntrack mark + `ss -K` so apps reconnect over the
live link. On stop or `--cleanup` it restores sysctls (`rp_filter`,
`src_valid_mark`) and removes the rules.

Note about `systemd-networkd`: by default it removes foreign `ip rule`s and
routes when reconfiguring a link, so the package installs a drop-in at
`/etc/systemd/networkd.conf.d/10-spojka.conf` and the daemon re-asserts its
rules itself (see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), Czech).

## Installation

Tested on Arch Linux (X11 + XFCE, `iwd`, `systemd-networkd`,
`systemd-resolved`, `nftables`, `iproute2`). NetworkManager is not used.
The package is built from the repo with `makepkg` (as a regular user, not
root):

```bash
cd ~/spojka
makepkg -f
sudo pacman -U spojka-0.1.0-3-x86_64.pkg.tar.zst
```

The package installs:

- `/usr/bin/spojkad`, `/usr/bin/spojka`, `/usr/bin/spojka-tray`,
  `/usr/bin/spojka-rescue`,
- `/usr/lib/systemd/system/spojkad.service` (capabilities
  `CAP_NET_ADMIN` + `CAP_NET_RAW`, runs as `root:spojka`, socket
  `/run/spojka/spojka.sock` 0660),
- `/etc/spojka/spojka.conf` — config template (`backup=`, upgrade creates
  `.pacnew`),
- `/etc/systemd/networkd.conf.d/10-spojka.conf` — disables networkd's foreign
  route/rule cleanup (takes effect after networkd restart / reboot),
- `.desktop` and tray autostart for XFCE, documentation in
  `/usr/share/doc/spojka/`.

The package does not enable the service by itself. After installing:

```bash
# 1) Edit config: wifi_ssid must match your home Wi-Fi.
#    For USB tethering, mobile_weight alone is enough (driver auto-detect);
#    for a hotspot on a second Wi-Fi adapter add mobile_ssid.
sudoedit /etc/spojka/spojka.conf

# 2) Add yourself to the spojka group and log out/in to XFCE
sudo gpasswd -a "$USER" spojka
id -nG

# 3) Start the daemon
sudo systemctl enable --now spojkad.service
systemctl status spojkad.service
journalctl -u spojkad.service -f

# 4) As your user
spojka status
spojka --show        # GUI window
spojka-tray          # tray icon (autostarts on login)
```

Example config (`examples/spojka.conf`):

```ini
wifi_iface = wlan5
wifi_ssid = MyHomeWiFi
wifi_weight = 50

# USB tethering is auto-detected by driver (rndis_host, cdc_ncm, ...).
# For a hotspot on a second Wi-Fi adapter, uncomment and set the SSID:
# mobile_ssid = MyHotspot
mobile_weight = 50

reject_ipv6 = true
```

`wifi_iface`/`mobile_iface` are only preferences — `wlan5`/`wlan6` numbers
change across reboots or USB re-plugs, so links are matched by SSID (or by
gateway in static mode). Uninstall:

```bash
sudo systemctl disable --now spojkad.service
sudo pacman -R spojka
# group spojka and /etc/spojka/spojka.conf stay behind; remove them manually if you want
```

## Usage

```bash
spojka status              # JSON status (links, marks, health, latency)
spojka on | off            # enable / disable Spojka (off only removes rules)
spojka mode both           # both | backup | wifi | mobile
spojka leave wifi          # system | wifi | mobile (clean up, leave only one link)
spojka --show              # GUI
spojka-tray                # tray icon + notifications
```

`leave` adds a temporary default route with metric 5 for the chosen link and
removes it automatically when the link disappears. The socket accepts only a
fixed set of commands (`status`, `on`, `off`, `mode …`, `leave …`); anything
else is rejected.

## When things go wrong

First, run the emergency cleanup (works offline, only removes Spojka's
changes):

```bash
sudo spojka-rescue        # installed package
sudo ./scripts/rescue.sh  # from the repo
```

It stops `spojkad`, deletes the `inet spojka` nft table, `ip rule` priorities
1101/1102/2101/2102, flushes tables 101/102, restores sysctls from
`/run/spojka/sysctl/`, removes `/run/spojka` and restarts `iwd` and
`systemd-networkd`. More in [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md)
(Czech).

Quick diagnostic checks:

```bash
ip rule show | grep -E '1101|1102|2101|2102'
ip route show table 101; ip route show table 102
sudo nft list table inet spojka
journalctl -u spojkad.service -n 50 --no-pager
```

## What is done and what is still missing

Done (phases 0–5): environment survey, `spojka-core` (rule generation +
tests), `spojkad` (link detection, health checks, failover, socket, `--test`,
`--cleanup`), CLI + Slint GUI + tray, modes/leave, PKGBUILD + systemd service
+ `spojka-rescue` + documentation.

**Missing / rough (and why this is an experiment):**

- Phase 6: diagnostics (`diag`), internet check after enabling, a
  `spojka panel` genmon module, failover history, an operation queue, and
  home Wi-Fi/hotspot selection in the GUI.
- **No packet-level bonding** — one connection = one link. That would need a
  VPN server (WireGuard/OpenMPTCProuter etc.) or per-app routing (only
  selected apps over both links) — not solved yet.
- IPv6 is rejected, not balanced; IPv6-only networks do not work.
- Only debugged on one machine (AMD FX-6350, two USB Wi-Fi adapters + USB
  tethering); other drivers/cards/networks may misbehave.
- The GUI is simple, the tray sometimes needs `xfce4-notifyd`, and lots of
  small things are missing (icons, translations, settings).
- The Arch package is not in AUR/official repos; building from the repo via
  `makepkg` takes a while (LTO).
- Documentation in `docs/` is currently Czech; an English translation is
  welcome. Code and comments are in English.
- Behaviour of `systemd-networkd`, `iwd` and the kernel can change — this is
  a young project and edge cases can show up at any time.

## Development and tests

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all          # 43 unit + nft syntax tests
./tests/netns.sh          # rootless netns integration (325 checks, debug + release)
bash -n scripts/rescue.sh spojka.install PKGBUILD
makepkg -f
```

`tests/netns.sh` runs without root in a network namespace (`unshare -rn`),
creates two veth links with `tc`, starts `spojkad` and tests connection
splitting, health failover, link loss, `off`/`on`, modes, `leave`, `--test`,
`SIGTERM`/`SIGKILL`, and recovery of rules after they are deleted by another
manager. Details: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) (Czech).

Repository layout:

```
crates/spojka-core/   pure logic: rules, config, IPC, detection, events
crates/spojkad/       daemon: apply, netlink, iwd, health, connections
crates/spojka/        Slint GUI + CLI
crates/spojka-tray/   tray icon (ksni) + notifications
scripts/rescue.sh     emergency network cleanup
packaging/            systemd unit, .desktop files, config templates, networkd drop-in
tests/netns.sh        rootless netns integration test
docs/                 architecture, development, troubleshooting, devlog, phase 0
docs/assets/          GUI screenshots
```

## Troubleshooting and contributing

- [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) — what to check when the
  network is broken, why `ip rule` sometimes disappears, known limitations
  (Czech).
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — exact marks, priorities, nft
  rules, failover behaviour (Czech).
- Issues and PRs are welcome. The most helpful reports include: hardware,
  `spojka status` output, `ip rule`, `nft list table inet spojka` and a bit of
  `journalctl -u spojkad`. This is a hobby experiment with no warranty — use
  it at your own risk.

## License

MIT (see [LICENSE](LICENSE)). Author: [ZiZiHigh](https://github.com/ZiZiHigh).
