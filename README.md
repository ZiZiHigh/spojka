# Spojka

**Experimentalní projekt.** Spojka spojuje dvě internetové linky (domácí
Wi-Fi + mobilní data / USB tethering) na Arch Linuxu s XFCE. Neváže pakety na
úrovni kernelu a nepotřebuje žádný vzdálený server — vyvažuje provoz **po
spojeních** pomocí policy routingu a nftables.

> ⚠️ **Pozor: je to experiment, ne hotový produkt.** Funguje na mém stroji
> (Arch + XFCE + `iwd` + `systemd-networkd`), ale ještě to chce hodně testování,
> oprav a dodělání. Může ti to rozbít síť — proto existuje `spojka-rescue`
> (viz [Když se něco pokazí](#když-se-něco-pokazí)). Pokud něco nefunguje,
> otevři issue; nejcennější jsou právě reálné zkušenosti z jiného hardwaru
> a jiných sítí.

## Proč to vzniklo

Doma mám Wi-Fi, která je fajn na běžné věci, ale když stahuju velké soubory
(modely, updaty, ISO…), je to otrava. Mobilní data přes USB tethering jsou
často rychlejší nebo „levnější“ na gigabajty, jenže používat jen mobil je
taky nepraktické. Chtěl jsem jednoduše stahovat přes obě linky naráz, bez
kupování VPS a bez složitého VPN bondingu.

Nápad: co kdyby se to nemuselo řešit po jednotlivých paketech, ale po
spojeních? Každé nové TCP spojení si vybere jednu linku, další spojení zase
tu druhou. Pro `aria2c -x4`, torrenty (spousta peer spojení) nebo Steam
(více souběžných stahování) to funguje překvapivě dobře. Říká se tomu
**Spojka** — protože spojuje dvě linky dohromady.

Celý vývoj včetně chyb, slepých uliček a oprav je v
[docs/DEVLOG.md](docs/DEVLOG.md). Není to marketing, je to deník.

## Co to umí (a co ne)

- Dvě linky: **Wi-Fi** (přes `iwd`, SSID se jen čte) a **mobil** (USB
  tethering `rndis_host` / `cdc_ncm` / `cdc_ether` / `ipheth`, nebo hotspot
  přes druhý Wi-Fi adaptér).
- Každé nové spojení dostane značku jedné linky; spojení drží svou linku po
  celou dobu života. Pořadí je deterministicky proložené, takže i malá dávka
  spojení se rozdělí (4 spojení → 2+2, 8 → 4+4, 30 → 15+15).
- Health checky každé 3 s; výpadek linky = nová spojení jdou živou linkou,
  zaseknutá spojení mrtvé linky se ukončí. Když je linka zpátky, sama se vrátí.
- Režimy `both`, `backup`, `wifi`, `mobile`; CLI `spojka`, Slint GUI, tray
  ikona v XFCE + notifikace; `spojka-rescue` pro úklid sítě.
- **Neumí** spojit jedno TCP spojení do dvou linek (to by chtělo VPN/VPS
  bonding). Jedno video, jeden soubor bez podpory range requestů nebo jedno
  pomalé spojení zůstane na jedné lince.
- **IPv6 je při běhu Spojky odmítnuté** (aplikace se mají přepnout na IPv4).
- Zatím jen **IPv4**, jen Arch + XFCE + `iwd` + `systemd-networkd`; sítě s
  IPv6-only nebo captive portálem nejsou vymyšlené.

## Jak stahovat: torrenty, Steam, aria2c

Nejdřív pravidlo číslo jedna: **po připojení druhé linky počkej ~15 s** (než
projde 5 zdravých health checků) a zkontroluj:

```bash
spojka status
# nebo GUI: spojka --show
```

Obě linky musí být `active` a `applied: true`. Když je jedna `failed` nebo
`absent`, Spojka jede jen po té druhé. Spojení vytvořená **před** zapnutím
Spojky se při aktivaci ukončí, ale spojení, která vznikla, když byla zdravá
jen jedna linka, už na ní zůstanou — proto při změně stavu restartuj
stahování / klienta.

### aria2c

```bash
aria2c -d /kam/stahovat -i seznam.txt -c -j1 -x4 -s4 -k1M \
  --file-allocation=none --auto-file-renaming=false \
  --auto-save-interval=10 --max-tries=0 --retry-wait=5
```

- `-x4 -s4` = 4 spojení na soubor → typicky 2 Wi-Fi + 2 mobil.
- Chceš víc parallelních spojení? `-x8 -s8` → cca 4+4 (nebo `-x16 -s16`).
- Server musí podporovat HTTP Range (`Accept-Ranges: bytes`) a soubor musí
  být aspoň `-k` velký, aby se rozdělil na segmenty. Když server range
  nepodporuje, `aria2c` stahuje jedním spojením a pojede jen jedna linka.
- Rychlejší linka toho stihne víc, takže poměr **přenesených dat** nemusí být
  50/50, i když spojení jsou 2+2. To je normální.
- Pozor na `-c` + velké soubory: když linka vypadne, `--max-tries=0
  --retry-wait=5` pomůže, aby se stahování nevzdalo.

### Torrenty (qBittorrent / Transmission / …)

Tady je to nejjednodušší: torrenty otevírají **mnoho spojení na různé peery**
a každé nové spojení si vybere linku, takže se provoz rozdělí sám. Žádné
speciální nastavení klienta netřeba.

Na co si dát pozor:
- Rozdělení je po spojeních, ne přesně 50/50 na datech — záleží, kolik peerů
  a jak rychlých zrovna je.
- Port forwarding / příchozí spojení funguje jen na jedné WAN (jednom
  rozhraní), takže pro seedování nebudeš dostupný přes obě linky stejně.
- Trackery a DHT vidí dvě různé veřejné IP adresy; obvykle to nevadí, ale
  někteří trackeři/klienti mohou být zmatení.
- Chceš, aby torrenty jely hlavně jednou linkou a zbytek druhou? To teď
  nejde jednoduše; můžeš změnit váhy (`wifi_weight`, `mobile_weight`) nebo
  použít režim `wifi`/`mobile` a torrent pouštět zvlášť (to je budoucnost).

### Steam

Steam stahuje z CDN přes více paralelních spojení, takže se obvykle rozdělí
mezi obě linky samo. Když se Steam „drží“ jen jedné linky:

1. Ověř, že obě linky jsou `active` (viz výše).
2. Stahování pozastav a zase spusť (nebo restartuj Steam) — nová spojení už
   dostanou rozdělenou značku.
3. Pokud Steam i tak použije jedno dlouhé spojení (HTTP/2 multiplex apod.),
   zůstane na jedné lince. To Spojka na úrovni spojení nevyřeší.

### Ostatní provoz

Běžné prohlížení, aktualizace a appky fungují normálně — každé nové spojení
se prostě přidělí jedné lince. Lokální síť (192.168.x.x, 10.x.x.x, loopback)
jde vždy přes systémovou tabulku `main`. IPv6 se při aktivní Spojce odmítá,
takže aplikace musí umět IPv4 fallback.

## Jak to funguje (lidsky)

V kernelu jsou na to tři malé stavebnice:

1. **Dvě routovací tabulky** — `101` pro Wi-Fi, `102` pro mobil. V každé je
   default route přes danou linku a její subnet.
2. **`ip rule` podle fwmarku** — `fwmark 0x101 lookup 101`,
   `fwmark 0x102 lookup 102`. Paket se značkou 0x101 tedy vždy odejde Wi-Fi,
   paket se značkou 0x102 mobilem.
3. **nftables** — při vzniku nového spojení (`ct state new`) mu nastaví
   `ct mark` podle proložené mapy (`numgen inc mod 100 map @marks`). Další
   pakety spojení značku převezmou. Health checky mají vlastní značky
   (0x53500001/2) a vlastní `ip rule`, takže se jimi výpadek neplete.

Démon `spojkad` (root, s capabilities) hlídá rozhraní přes netlink a `iwd`
D-Bus (jen čte), každé 3 s dělá health check (TCP na `1.1.1.1:443` a
`8.8.8.8:443`, socket svázaný s linkou a health markem) a podle stavu
přepíná nft tabulku a pravidla. Při výpadku linky ukončí její spojení přes
conntrack mark + `ss -K`, aby se aplikace reconnectly přes živou linku. Při
vypnutí nebo `--cleanup` vrátí sysctly (`rp_filter`, `src_valid_mark`) a
uklidí pravidla.

Poznámka k `systemd-networkd`: ten defaultně maže cizí `ip rule`/routes při
rekonfiguraci linky, takže balíček instaluje drop-in
`/etc/systemd/networkd.conf.d/10-spojka.conf` a démon si pravidla navíc sám
re-assertuje (viz [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)).

## Instalace

Testováno na Arch Linuxu (X11 + XFCE, `iwd`, `systemd-networkd`,
`systemd-resolved`, `nftables`, `iproute2`). NetworkManager se nepoužívá.
Balíček se staví z repa přes `makepkg` (jako běžný uživatel, ne root):

```bash
cd ~/spojka
makepkg -f
sudo pacman -U spojka-0.1.0-2-x86_64.pkg.tar.zst
```

Balíček nainstaluje:

- `/usr/bin/spojkad`, `/usr/bin/spojka`, `/usr/bin/spojka-tray`,
  `/usr/bin/spojka-rescue`,
- `/usr/lib/systemd/system/spojkad.service` (capabilities
  `CAP_NET_ADMIN` + `CAP_NET_RAW`, běží jako `root:spojka`, socket
  `/run/spojka/spojka.sock` 0660),
- `/etc/spojka/spojka.conf` — šablona konfigurace (`backup=`, při upgradu
  vznikne `.pacnew`),
- `/etc/systemd/networkd.conf.d/10-spojka.conf` — vypne mazání cizích rout a
  rules networkd (projeví se po restartu networkd / rebootu),
- `.desktop` a autostart tray pro XFCE, dokumentaci v `/usr/share/doc/spojka/`.

Službu balíček sám nezapne. Po instalaci:

```bash
# 1) Uprav config: wifi_ssid musí odpovídat tvé domácí Wi-Fi,
#    pro USB tethering stačí mobile_weight (auto-detekce podle driveru),
#    pro hotspot přes druhý Wi-Fi adaptér doplň mobile_ssid.
sudoedit /etc/spojka/spojka.conf

# 2) Přidej se do skupiny spojka a odhlas se/přihlas do XFCE
sudo gpasswd -a "$USER" spojka
id -nG

# 3) Spusť démona
sudo systemctl enable --now spojkad.service
systemctl status spojkad.service
journalctl -u spojkad.service -f

# 4) Uživatelsky
spojka status
spojka --show        # GUI okno
spojka-tray          # ikona v tray (autostart po přihlášení)
```

Příklad konfigurace (`examples/spojka.conf`):

```ini
wifi_iface = wlan5
wifi_ssid = MojeDomaciWiFi
wifi_weight = 50

# USB tethering se pozná automaticky podle driveru (rndis_host, cdc_ncm, ...).
# Pro hotspot přes druhý Wi-Fi adaptér odkomentuj a nastav SSID:
# mobile_ssid = MujHotspot
mobile_weight = 50

reject_ipv6 = true
```

`wifi_iface`/`mobile_iface` jsou jen preference — čísla `wlan5`/`wlan6` se po
restartu nebo přepojení USB mění, proto se linka hledá podle SSID (nebo
v statickém režimu podle gateway). Odinstalování:

```bash
sudo systemctl disable --now spojkad.service
sudo pacman -R spojka
# skupina spojka a /etc/spojka/spojka.conf zůstávají, smaž ručně pokud chceš
```

## Ovládání

```bash
spojka status              # JSON stav (linky, marky, zdraví, latence)
spojka on | off            # zapnout / vypnout Spojku (off jen uklidí pravidla)
spojka mode both           # both | backup | wifi | mobile
spojka leave wifi          # system | wifi | mobile (uklidí a nechá jen vybranou)
spojka --show              # GUI
spojka-tray                # tray ikona + notifikace
```

`leave` přidá vybrané lince dočasnou default routu s metrikou 5 a po jejím
zmizení ji samo uklidí. Socket přijímá jen pevně dané příkazy
(`status`, `on`, `off`, `mode …`, `leave …`), nic jiného.

## Když se něco pokazí

Nejdřív nouzový úklid (funguje bez internetu, jen odstraní změny Spojky):

```bash
sudo spojka-rescue        # nainstalovaný balíček
sudo ./scripts/rescue.sh  # z repa
```

Zastaví `spojkad`, smaže nft tabulku `inet spojka`, `ip rule` priority
1101/1102/2101/2102, vyprázdní tabulky 101/102, vrátí sysctly z
`/run/spojka/sysctl/`, smaže `/run/spojka` a restartuje `iwd` a
`systemd-networkd`. Víc v [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md).

Rychlé diagnostické kontroly:

```bash
ip rule show | grep -E '1101|1102|2101|2102'
ip route show table 101; ip route show table 102
sudo nft list table inet spojka
journalctl -u spojkad.service -n 50 --no-pager
```

## Co je hotové a co ještě chybí

Hotové (fáze 0–5): průzkum prostředí, `spojka-core` (generování pravidel +
testy), `spojkad` (detekce linek, health checky, failover, socket, `--test`,
`--cleanup`), CLI + Slint GUI + tray, režimy/odpojení, PKGBUILD + systemd
služba + `spojka-rescue` + dokumentace.

**Chybí / bolí (a proto je to experiment):**

- Fáze 6: diagnostika (`diag`), kontrola internetu po zapnutí, genmon modul
  „spojka panel“, historie přepínání, fronta operací, výběr domácí Wi-Fi /
  hotspotu v GUI.
- **Žádný paketový bonding** — jedno spojení = jedna linka. Na to by byl
  potřeba VPN server (WireGuard/OpenMPTCProuter apod.) nebo per-app routing
  (jen vybrané aplikace přes obě linky) — zatím neřešeno.
- IPv6 se odmítá, nevyvažuje; IPv6-only sítě nefungují.
- Ladění jen na jednom stroji (AMD FX-6350, dva USB Wi-Fi adaptéry + USB
  tethering); jiné drivery/karty/sítě mohou zlobit.
- GUI je jednoduché, tray občas potřebuje `xfce4-notifyd`, chybí spousta
  drobností (ikony, překlady, nastavení).
- Arch balíček není v AUR/repu, build z repa trvá přes `makepkg` (LTO).
- Dokumentace je česky, kód/komentáře anglicky; chybí anglické README pro
  širší publikum.
- Může se měnit chování `systemd-networkd`, `iwd` a kernelu — projekt je
  mladý a rozbitý edge-case se může objevit kdykoli.

## Vývoj a testy

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all          # 43 unit + nft syntax testů
./tests/netns.sh          # rootless netns integrace (325 kontrol, debug i release)
bash -n scripts/rescue.sh spojka.install PKGBUILD
makepkg -f
```

`tests/netns.sh` běží bez rootu v síťovém namespace (`unshare -rn`), vytvoří
dvě veth linky s `tc`, spustí `spojkad` a testuje rozdělení spojení, health
failover, výpadky, `off`/`on`, režimy, `leave`, `--test`, `SIGTERM`/`SIGKILL`
i obnovu pravidel po jejich smazání cizím správcem. Podrobnosti:
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

Struktura:

```
crates/spojka-core/   čistá logika: pravidla, config, IPC, detekce, events
crates/spojkad/       démon: apply, netlink, iwd, health, connections
crates/spojka/        Slint GUI + CLI
crates/spojka-tray/   tray ikona (ksni) + notifikace
scripts/rescue.sh     nouzový úklid sítě
packaging/            systemd unit, .desktop, config šablony, networkd drop-in
tests/netns.sh        rootless netns integrační test
docs/                 architektura, vývoj, troubleshooting, deník, fáze 0
```

## Řešení problémů a přispívání

- [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) — co zkontrolovat při
  rozbité síti, proč se občas ztratí `ip rule`, známá omezení.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — přesné značky, priority,
  nft pravidla, chování za výpadku.
- Issue / PR jsou vítané. Nejvíc pomůže: hardware, výstup `spojka status`,
  `ip rule`, `nft list table inet spojka` a kousek `journalctl -u spojkad`.
  Je to hobby experiment bez jakékoliv záruky — používej na vlastní riziko.

## Licence

MIT (viz [LICENSE](LICENSE)). Autor: [ZiZiHigh](https://github.com/ZiZiHigh).
