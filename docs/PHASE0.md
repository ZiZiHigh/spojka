# Fáze 0 — průzkum prostředí

Datum: 2026-12-28. Provedeno pouze čtení (žádné `sudo`, žádné změny sítě).

## Hardware a síťová rozhraní

| Rozhraní | Typ | Driver / HW | Stav při průzkumu |
|---|---|---|---|
| `lo` | loopback | — | up |
| `enp5s0` | ethernet | `xx:xx:xx:xx:xx:01` | NO-CARRIER (down) |
| `wlan5` | Wi-Fi (USB) | TP-Link TL-WN822N v4 (RTL8192EU), `rtl8xxxu` | connected, SSID `DomaciWiFi`, `192.168.88.19/24`, gw `192.168.88.1`, metrika 600 |
| `wlan6` | Wi-Fi (USB) | TP-Link AR9271 (ath9k_htc), `xx:xx:xx:xx:xx:02` | připojen později; při průzkumu disconnected |

- `wlan5` má jen link-local IPv6 (`fe80::…`), **žádnou globální IPv6**.
- Druhý adaptér `wlan6` byl připojen během práce (má být pro druhý Wi-Fi zdroj /
  hotspot experiment). V `iwd` je vidět jako samostatné zařízení (phy6).
- `usb0`/tethering rozhraní zatím nebylo fyzicky ověřené.

### IP a routy (výchozí stav)
- `ip -j route`: default via `192.168.88.1 dev wlan5 proto dhcp metric 600`,
  dále `8.8.8.8`, `10.35.1.1` přes wlan5, subnet `192.168.88.0/24` a gw route.
- `ip -j -6 route`: jen `fe80::/64 dev wlan5`.
- `ip rule`: jen default (`local`, `main`, `default`), žádné zbytky Spojky.
- `/run/spojka` neexistuje.

## Služby

| Služba | Stav | Poznámka |
|---|---|---|
| `iwd` 3.12-2 | active/enabled | `/etc/iwd/` prázdné, žádný `main.conf`; známé sítě `DomaciWiFi`, `MobilniHotspot` |
| `systemd-networkd` 262.3-1 | active/enabled | DHCPv4 pro Wi-Fi, `20-wlan.network` (`RouteMetric=600`) |
| `systemd-resolved` | active | stub `127.0.0.53`, `/etc/resolv.conf` symlink na stub |
| `systemd-networkd-wait-online` | enabled | proto musí být nová USB .network s `RequiredForOnline=no` |
| `NetworkManager` | inactive/disabled | nepoužívá se |
| `dhcpcd` | inactive/disabled | nepoužívá se |
| `xfce4-notifyd` 0.9.7 | Běží (D-Bus aktivace) | notifikace budou fungovat |

### Konfigurace systemd-networkd
- `/etc/systemd/network/20-ethernet.network`: `Type=ether`, `Kind=!*`,
  `DHCP=yes`, `RequiredForOnline=routable`, `RouteMetric=100`.
- `/etc/systemd/network/20-wlan.network`: `Type=wlan`, `DHCP=yes`,
  `RouteMetric=600`.
- `/etc/systemd/network/20-wwan.network`: `Type=wwan`, `DHCP=yes`, `RouteMetric=700`.

### DNS
- Per-link DNS z DHCP na wlan5: `192.168.88.1`, `10.35.1.1`, `8.8.8.8`.
- Global fallback: `9.9.9.9`, `1.1.1.1`, `8.8.8.8` (+ IPv6).
- `/etc/systemd/resolved.conf` je výchozí, `resolved.conf.d/` neexistuje.

### sysctl
- `net.ipv4.conf.all.rp_filter = 0`, `default = 2`, `wlan5 = 2`, `enp5s0 = 2`
- `net.ipv4.conf.all.src_valid_mark = 0`
- `/etc/sysctl.d/99-optimize.conf` (uživatelský soubor) rp_filter neřeší.

## XFCE
- XFCE 4.20, `xfce4-panel 4.20.9`.
- Panel plugin-6 = `systray` (běží, StatusNotifierItem půjde).
- Plugin-13 = `genmon 4.3.0`, command `iwd-applet --genmon`, update 5 s.
  Panel je dole (jako Windows); uživatel si nový genmon modul umístí sám do
  pravého dolního rohu.
- `~/.config/xfce4/panel/` obsahuje jen launcher konfigurace.

## Vývojové prostředí
- Jádro 7.3.10-arch1-1, Arch Linux rolling.
- `rustc 1.100.1`, `cargo 1.100.1`, edition 2024; `gcc`, `pkg-config`, `cmake`.
- `nft 1.1.7`, `iproute2`, `ss`, `iwctl`; `iw` binárka **chybí** (nepotřebná).
- `clang`, `jq`, `shellcheck` chybí.
- Moduly: `nft_numgen`, `nft_ct`, `nft_masq`, `nft_nat`, `nft_fib_inet`,
  `nft_reject_inet`, `cls_cgroup`, `sch_ingress`; `CONFIG_NET_CLS_CGROUP=m`.
- USB tethering moduly: `rndis_host`, `cdc_ncm`, `cdc_ether`, `ipheth`, `usbnet`.
- `unshare -rn true` funguje (netns bez rootu; uživatel není v sudo/root).
- `usbmuxd` chybí (iPhone se neřeší, `libimobiledevice` je).
- Existující projekt `~/iwd-xfce` (zbus 6.8, gtk 0.19, `iwd-applet`/`iwd-gui`
  v `/usr/local/bin`) — vzor pro iwd D-Bus kód.

## Zjištěné pasti a odchylky od zadání

1. **USB tethering `.network` musí být `10-spojka-usb.network`, ne `20-…`.**
   `20-ethernet.network` matchuje `Type=ether` a je abecedně dřív, takže by
   USB tethering (který je také `ether`) sebral a dal mu metriku 100.
   Nový soubor by měl mít `RouteMetric=700` (pod Wi-Fi 600), `RequiredForOnline=no`.
2. **Druhý Wi-Fi adaptér** (`wlan6`) je k dispozici až od 28. 12. 2026, hotspot
   část (12.5) je experiment na konec.
3. **IPv6 vyvažování** je bez globální IPv6 neotestovatelné → první verze
   veřejné IPv6 rejectuje, viz `Policy::reject_ipv6`.
4. **DNS**: nepřepisovat `/etc/resolv.conf`; systemd-resolved už má per-link DNS
   i fallback. Případný drop-in `resolved.conf.d` jen po domluvě.
5. **Přepnutí při výpadku**: mrtvá tabulka 101/102 by blackholovala značkované
   pakety → v netns ověřit fallback (více lookupů v `ip rule` nebo přepínání
   značek v nft).
6. **Stejný subnet na obou linkách**: do každé tabulky patří i connected subnet
   route (`ip route replace <subnet> dev <iface> scope link table <N>`) a
   `default via <gw> dev <iface> table <N>`; ověřeno v netns, že funguje i pro
   dvě rozhraní se stejným rozsahem.
7. **git identita**: globální `user.name`/`user.email` prázdné; repo má lokální
   identitu `ZiZiHigh <ZiZiHigh@users.noreply.github.com>` (stejně jako `~/iwd-xfce`).
8. **sudo nemáme**: změny v `/etc`, systemd jednotkách, skupině `spojka` a
   instalace se předávají uživateli jako příkazy ke schválení.

## Rozhodnutí uživatele (2026-12-28)
- Dokumentovat úplně vše (včetně chyb a oprav) pro zveřejnění na GitHubu.
- Genmon modul později; uživatel si ho sám umístí do pravého dolního rohu panelu.
- iPhone / `usbmuxd` neřešit.
