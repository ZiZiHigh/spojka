# Vývoj

## Konvence

- Komunikace s uživatelem česky; kód, komentáře a názvy anglicky; texty v GUI
  a dokumentace česky.
- Žádné zbytečné závislosti: nová knihovna jen přes `cargo add` a API ověřit
  v dokumentaci (Context7 / oficiální docs).
- `ip` a `nft` vždy polem argumentů, nikdy přes shell.
- `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all`
  po každé změně.
- Po každé fázi: commit + krátké shrnutí + návod na ověření + čekat na uživatele.

## Bezpečnost při práci se sítí

- Nikdy nespouštět `sudo` ani neměnit síť uživatele bez jeho výslovného
  souhlasu (běžíme přes stejné připojení).
- Síťovou logiku testovat v netns: `unshare -rn` (funguje bez rootu na tomto
  stroji). `tests/netns.sh` přibude ve fázi 2.
- `rescue.sh` musí fungovat bez internetu a být první věc, která se napíše.
- Bez souhlasu neupravovat `/etc/iwd`, `/etc/systemd/network`,
  `/etc/systemd/resolved.conf*`, `systemd-networkd` ani `iwd`.

## Stavitelné a testovatelné

```bash
cd ~/Projekty/spojka
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all
./tests/netns.sh
bash -n scripts/rescue.sh
```

Plný build workspace (`cargo build --release` / `cargo check --all-targets`)
stahuje a kompiluje Slint (winit, fontique, software renderer) a ksni; první
build je výrazně delší než u démona. `cargo test --all` už dnes pokrývá
`spojka-core` (pravidla, config, detekce včetně změny čísla `wlanX`, IPC,
events), `spojkad` (apply/parse), `spojka` (formátování, CLI summary) a tray
(logika stavu/ikon).

Integrační test `crates/spojka-core/tests/nft_syntax.rs` pouští
`unshare -rn nft -c -f -` na vygenerovaný skript; bez dostupného userns se
přeskočí (ne selhání). `nft -c` jen validuje, nic neaplikuje.

## Netns pokusy (bez rootu)

```bash
unshare -rn sh -c '
  ip link add wlan5 type dummy
  ip link add wlan6 type dummy
  ip addr add 192.168.88.19/24 dev wlan5
  ip addr add 192.168.88.29/24 dev wlan6
  ip link set wlan5 up; ip link set wlan6 up
  ip route replace 192.168.88.0/24 dev wlan5 scope link table 101
  ip route replace default via 192.168.88.1 dev wlan5 table 101
  ip route replace 192.168.88.0/24 dev wlan6 scope link table 102
  ip route replace default via 192.168.88.1 dev wlan6 table 102
  ip rule add fwmark 0x101 lookup 101 priority 1101
  ip rule add fwmark 0x102 lookup 102 priority 1102
  nft -f - <<EOF
  table inet spojka { chain output { type route hook output priority mangle; policy accept; } }
  EOF
  ip route get 1.1.1.1 mark 0x102
'
```

Poznámka: `ip route replace default via GW dev IFACE table N` funguje i bez
subnet route v tabulce (kernel si gateways ověří přes main), ale connected
subnet route v tabulce je potřeba pro korektní ARP/ND a stejné subnety na obou
rozhraních. Proto ji `spojka-core` generuje vždy, když je subnet známý.

## Zjišťování stavu systému (read-only)

```bash
ip -br addr; ip route; ip -6 route; ip rule
iwctl device list; iwctl station list
networkctl status <iface>
resolvectl status
sysctl net.ipv4.conf.all.rp_filter net.ipv4.conf.all.src_valid_mark
systemctl is-active iwd systemd-networkd systemd-resolved
rg -n 'plugin-|systray|genmon' ~/.config/xfce4/xfconf/xfce-perchannel-xml/xfce4-panel.xml
```

## Netns integrační test démona

```bash
./tests/netns.sh
```

Skript se sám re-execne přes `unshare -rn` (bez rootu; host síť se nemění).
Uvnitř vytvoří veth páry `wlan5`/`wlan6` (klient) ↔ `srv5`/`srv6` (server
v druhém netns vytvořeném `unshare -n`), `tc` tbf/netem na obou linkách,
TCP server na simulované „internetové“ adrese `1.1.1.1:18080` (na `lo`
serverového netns), health listener na `:443` (pro `1.1.1.1` i `8.8.8.8`) a
hlavní default route přes wlan5 (jako networkd na hostu). Délku health
intervalu zkracuje jen pro test přes `SPOJKA_HEALTH_INTERVAL_MS=200`.
Test ověřuje: socket + práva, ip rule/route/nft obsah, směrování podle značek
a health značek, JSON IPC a odmítnutí neznámého příkazu, rozdělení 30 spojení
mezi obě linky, health failover (výpadek mobilu → jen wifi + `ss -K`, návrat
po 5 úspěších, zmizení rozhraní `ip link down` → okamžité odstranění a návrat,
výpadek obou linek → smazání nft při zachování health pravidel a obnova),
`off`/`on` úklid a obnovu sysctl, režimy `backup` (mobil jen při výpadku
Wi-Fi), `wifi`, `mobile`, `both` včetně směrování nových spojení, `leave
wifi`/`mobile` (úklid, dočasná default route metric 5, přesun/zmizení
routy po `ip link down`, status `leave`), `leave system`, `on` po leave,
statický config s neexistujícím `wifi_iface = wlan99` a správnou gatewayí
(musí najít skutečný adaptér), `SIGTERM`, `--test 2`, `SIGKILL` + `--cleanup`.
Vypíše `INFO: spojkad RSS = … kB`. Aktuálně **322 kontrol** (debug i release
binárka), včetně přesného rozdělení 30 nových spojení 15/15, dávky 4 spojení
2/2 a ukončení nemarkovaného spojení při přechodu `off` → `on`.

Pozn.: v netns klient je potřeba default route v `main`, jinak output hook
nikdy neuvidí paket (route lookup je před netfilter outputem) — viz
ARCHITECTURE.md. Netns test používá statický config bez `ssid`/`mobile_ssid`,
proto démon v testu iwd D-Bus vůbec nevolá (`needs_iwd=false`) a nesplete se
s reálným `wlan5` na hostu (sysfs je v netns vidět globálně). Rootless netns
neumí přečíst `/proc/net/nf_conntrack`, takže `ss -K` tam jde fallbackem přes
`ss -Htn state established` (na hostu jako root se použije conntrack mark).

## Testování GUI, tray a CLI bez rootu a bez změny sítě

Daemon na produkčním socketu měnit nechceme; `spojka-core::ipc::socket_path()`
a tedy CLI/GUI/tray čtou `SPOJKA_SOCKET`. Pro rychlý test stačí falešný
Unixový socket v Pythonu, který odpovídá na `status` a ostatní příkazy
zapisuje do logu (skript ulož do souboru a spusť, ať se nepletou heredocy):

```python
# /tmp/opencode/fake_spojka.py
import json, os, socket
path = "/tmp/opencode/spojka-test.sock"
try:
    os.unlink(path)
except FileNotFoundError:
    pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path)
srv.listen(16)
while True:
    conn, _ = srv.accept()
    line = conn.recv(256).decode().strip()
    print("IPC:", line, flush=True)
    if line == "status":
        reply = {
            "ok": True, "enabled": True, "applied": True,
            "reject_ipv6": True, "mode": "both", "leave": None,
            "links": [
                {"id": "wifi", "iface": "wlan5", "gateway": "192.168.88.1",
                 "subnet": "192.168.88.0/24", "table": 101, "mark": "0x101",
                 "weight": 50, "healthy": True, "state": "active",
                 "failures": 0, "successes": 0, "latency_ms": 12},
                {"id": "mobile", "iface": "wlan6", "gateway": "192.168.42.129",
                 "subnet": "192.168.42.0/24", "table": 102, "mark": "0x102",
                 "weight": 50, "healthy": True, "state": "active",
                 "failures": 0, "successes": 0, "latency_ms": 35},
            ],
        }
    else:
        reply = {"ok": True, "result": line, "error": None}
    conn.sendall((json.dumps(reply) + "\n").encode())
    conn.close()
```

```bash
python3 /tmp/opencode/fake_spojka.py &
export SPOJKA_SOCKET=/tmp/opencode/spojka-test.sock
./target/release/spojka status
./target/release/spojka on
SPOJKA_THEME=light timeout 5 ./target/release/spojka --show   # okno se po 5 s zabije
timeout 5 ./target/release/spojka-tray                        # ikona se na 5 s objeví v tray
```

Na hostu (DISPLAY `:0.0`) se hodí jen krátké `timeout` spuštění pro ověření,
že se okno/ikona skutečně vytvoří; delší testování nechat na uživateli.
RSS měř při běhu přes `awk '/VmRSS/{print $2}' /proc/<pid>/status`.
Bez `xvfb`/`xdotool`/`xwd` na hostu nelze dělat screenshoty; vizuální kontrola
je na uživateli. Notifikace lze testovat `notify-send 'Test' 'Ahoj'`.

## Balení (PKGBUILD, fáze 5)

`makepkg` se pouští **jako uživatel** v kořeni repa (nikdy přes sudo/root):

```bash
cd ~/Projekty/spojka
bash -n scripts/rescue.sh spojka.install PKGBUILD
makepkg -f
bsdtar -tf spojka-0.1.0-1-x86_64.pkg.tar.zst     # seznam souborů
bsdtar -xOf spojka-0.1.0-1-x86_64.pkg.tar.zst .PKGINFO
pacman -Qip spojka-0.1.0-1-x86_64.pkg.tar.zst     # metadata (backup, depends…)
pacman -Qlp spojka-0.1.0-1-x86_64.pkg.tar.zst     # vlastněné cesty
# kontrola syntaxe unitů a .desktop (bez instalace):
systemd-analyze verify packaging/spojkad.service # před instalací varuje, že /usr/bin/spojkad neexistuje
desktop-file-validate packaging/spojka.desktop packaging/spojka-tray.desktop
```

- `makepkg` nemůže běžet jako root; balíček pak uživatel nainstaluje sám
  (`sudo pacman -U spojka-0.1.0-1-x86_64.pkg.tar.zst`), teprve pak vznikne
  `/etc/spojka/spojka.conf`, skupina `spojka` (přes `spojka.install`) a
  systemd služba. Do té doby `systemd-analyze verify` hlásí chybějící
  `/usr/bin/spojkad` — je to očekávané.
- `source=()` je prázdné, `build()` staví z `$startdir` (pracovní strom).
  Výstupy `/pkg`, `/src` a `*.pkg.tar.zst` jsou v `.gitignore`.
- Šablona `packaging/spojka.conf` se parsuje v unit testu
  (`driver_only_mobile_block_and_example_config_parse` v `config.rs`), aby
  rozbitý nebo nevalidní instalovaný config nezůstal bez povšimnutí.
- Instalační skript (`spojka.install`) se při buildu nespouští. Jeho běh
  ověří až instalace/odinstalace balíčku (na hostu, se souhlasem uživatele).
- `packaging/spojkad.service` používá `RuntimeDirectory=spojka` +
  `RuntimeDirectoryMode=2775` + `Group=spojka`; `ExecStopPost` je
  `/usr/bin/spojkad --cleanup`. Bez `RuntimeDirectoryPreserve=` (default
  `no` systemd adresář smaže až po `ExecStopPost`, takže úklid funguje).

## Ruční ověření na hostu (až po schválení uživatele)

```bash
# bezpečný test: po 60 s se samo vrátí; config s wifi_iface+wifi_ssid
# (iwd se jen čte) a mobile_ssid/USB auto-detekcí
sudo ./target/release/spojkad --config examples/spojka.conf --test 60
# v jiném terminálu:
ip rule; ip route show table 101; ip route show table 102
nft list table inet spojka
./target/release/spojka status      # stav linek včetně healthy/state/latency_ms
./target/release/spojka mode backup # both|backup|wifi|mobile
./target/release/spojka leave wifi  # úklid + dočasná route metric 5
ip route show default | grep metric
curl --interface wlan5 https://ifconfig.me
./target/release/spojka --show      # GUI (uživatel, ne root)
./target/release/spojka-tray        # tray (uživatel, ne root)
```

Na hostu se nespouští bez výslovného souhlasu! Ve fázi 4 stačí netns testy +
unit testy + krátké spuštění GUI/tray proti falešnému socketu (`SPOJKA_SOCKET`)
a read-only ověření prostředí (iwd D-Bus, `xfce4-notifyd`, `curl --interface
wlan5 https://ifconfig.me`; bez zásahu do sítě).

## Git

- Repo: `~/Projekty/spojka`, lokální identita `ZiZiHigh <ZiZiHigh@users.noreply.github.com>`
  (globální `user.name`/`user.email` nejsou nastavené).
- Veřejný repozitář: `https://github.com/ZiZiHigh/spojka` (`origin`).
- Commity po fázích, české shrnutí v popisu commitu, žádná tajemství/klíče v repu.

## Profil buildu a cíle výkonu

`[profile.release]`: `opt-level = "z"`, `lto = true`, `codegen-units = 1`,
`strip = true`, `panic = "abort"`. Cíle RSS: démon < 10 MB, tray < 10 MB,
GUI < 40 MB. Skutečná čísla měřit a zapisovat do DEVLOGu.

## Prostředí

Podrobnosti o hardwaru, službách, XFCE, jádře a zjištěných pastech:
[PHASE0.md](PHASE0.md).
