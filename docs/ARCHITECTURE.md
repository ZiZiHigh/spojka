# Architektura a návrh pravidel

Tento dokument popisuje síťový návrh Spojky a kontrakt mezi `spojka-core`,
`spojkad`, `rescue.sh`, GUI/CLI `spojka` a tray `spojka-tray`.

## Základní principy

- Vyvažuje se **po spojeních** (per-connection), ne po paketech: každé
  TCP/QUIC spojení jde celou dobu jednou linkou. Zrychlí se jen provoz s více
  souběžnými spojeními. Kernel bonding/teaming se nepoužívá.
- Žádný vzdálený server, žádné tunely.
- Po výpadku linky se její rozjetá spojení nepřesunou; démon je ukončí (`ss -K`)
  a aplikace je navážou znovu (fáze 3).
- `ip` a `nft` se volají polem argumentů (`Command::args`), nikdy přes shell.
- Žádná síťová změna se nedělá bez schválení uživatele; testuje se v netns.

## Značky, tabulky a priority

| Linka | `LinkId` | routovací tabulka | `fwmark` / `ct mark` | health `SO_MARK` | `ip rule` priorita (link / health) |
|---|---|---|---|---|---|
| Wi-Fi | `LinkId::Wifi` | 101 | `0x101` | `0x53500001` | 1101 / 2101 |
| Mobil | `LinkId::Mobile` | 102 | `0x102` | `0x53500002` | 1102 / 2102 |

- `fwmark` se používá i jako `ct mark`; na začátku každého paketu se `ct mark`
  zkopíruje do `meta mark` (skb mark), aby ho `ip rule fwmark` vidělo.
- Značky jsou v `spojka-core::rules` (`LinkId::mark()`, `health_mark()`,
  `rule_priority()`, `health_rule_priority()`), `rescue.sh` je mirroruje
  (1101, 1102, 2101, 2102, tabulky 101/102).

## nftables

Tabulka `inet spojka`, skript se aplikuje atomicky: `destroy table inet spojka`
+ nová definice v jednom `nft -f -` (jedna netlink transakce, žádná mezera).

### `map marks` (jen při 2 aktivních linkách)
```nft
map marks {
    type mark : mark
    elements = { 0 : 0x101, 1 : 0x102, 2 : 0x101, 3 : 0x102, ... }
}
```
Váhy se normalizují na 100 slotů (podíl první linky clamp 1..99) a marky jsou
v mapě **proložené** podle Bresenhamova zaokrouhlení (`weighted_sequence`), ne
jako dva souvislé intervaly. Nová spojení pak jdou přes `numgen inc mod 100`,
takže po sobě jdoucí spojení střídají linky: 4 spojení → 2+2, 8 → 4+4,
16 → 8+8 (i při 50/50; u jiných vah je každý prefix váhy do jednoho spojení).
`numgen random` se nepoužívá — u malých dávek (`aria2c -x4`/`-x8`) mohl
náhodou padnout všechna spojení na jednu linku. Při jedné aktivní lince se map
i numgen vynechají a `ct mark` se nastaví přímo.

### `chain output` (`type route hook output priority mangle`)
1. `oifname "lo" return` — lokální provoz se neznačkuje.
2. `ip daddr { … } return` / `ip6 daddr { … } return` — přeskočí se:
   `10.0.0.0/8`, `100.64.0.0/10`, `127.0.0.0/8`, `169.254.0.0/16`,
   `172.16.0.0/12`, `192.168.0.0/16`, `224.0.0.0/4`, `255.255.255.255`,
   `::1`, `fc00::/7`, `fe80::/10`, `ff00::/8`. Ty jdou systémovou tabulkou `main`.
3. Volitelně `meta nfproto ipv6 reject with icmpx type admin-prohibited` —
   `Policy::reject_ipv6`, dokud IPv6 neumíme vyvažovat.
4. `meta mark != 0 return` — pakety, které už značku mají (health checky přes
   `SO_MARK`), se nepřeznačují.
5. `ct state new ct mark set numgen inc mod 100 map @marks` (nebo konstanta
   při jedné lince) — nové spojení dostane linku podle vah (deterministicky
   proloženě).
6. `meta mark set ct mark` — všechny pakety spojení jdou stejnou linkou.

### `chain prerouting` (`type filter hook prerouting priority mangle`)
Pro každou linku:
```nft
iifname "wlan5" ct state new ct mark set 0x101 meta mark set 0x101
```
Příchozí nová spojení dostanou značku podle vstupního rozhraní, aby odpovědi
odešly stejnou cestou. Existující spojení si drží svůj `ct mark`.

### `chain postrouting` (`type nat hook postrouting priority srcnat`)
```nft
oifname "wlan5" meta mark 0x101 masquerade
oifname "wlan6" meta mark 0x102 masquerade
```
Masquerade na obou linkách. *(Poznámka: na domácím routeru za NAT je to
většinou nadbytečné, ale zadání ho chce a pomůže, když je linka bez NAT.)*

## Routovací tabulky

Pro každou aktivní linku:
```
ip route replace <subnet> dev <iface> scope link table <table>
ip route replace default via <gateway> dev <iface> table <table>
```
Connected route je součástí tabulky, aby fungovalo i dvou linek se stejným
rozsahem adres (např. `192.168.88.0/24` na obou). Ověřeno v netns:
`ip route get 1.1.1.1 mark 0x102` vybere správné zařízení i zdrojovou adresu.

`ip rule`:
```
ip rule add fwmark 0x101 lookup 101 priority 1101
ip rule add fwmark 0x53500001 lookup 101 priority 2101
ip rule add fwmark 0x102 lookup 102 priority 1102
ip rule add fwmark 0x53500002 lookup 102 priority 2102
```
`priority 0` (`local`) je pořád první → lokální adresy fungují.

## sysctl

Po dobu běhu Spojky:
- `net.ipv4.conf.all.rp_filter = 2` (a případně per-interface hodnoty; current
  stav na stroji už je 2)
- `net.ipv4.conf.default.rp_filter = 2`
- `net.ipv4.conf.all.src_valid_mark = 1`

Původní hodnoty ukládá démon do `/run/spojka/sysctl/<dotted.key>` (obsah =
původní hodnota). `rescue.sh` je vrátí a smaže `/run/spojka`.

## Výpadky linek a detekce (fáze 3)

### Detekce
- **iwd D-Bus (jen pro čtení)**: `net.connman.iwd` přes `zbus` — z
  `Device.Name` + `Station.State`/`ConnectedNetwork` dostane démon pro každé
  Wi-Fi rozhraní SSID (nebo `None`, když stanice není připojená). Spojka iwd
  neovládá: neregistruje agenta, nepřipojuje/neodpojuje, nemění config.
  `iwd-applet` z `~/iwd-xfce` je bezstavový genmon a iwd-gui registruje agenta
  jen během připojování, takže si navzájem nepřekážejí.
- **netlink**: `NETLINK_ROUTE` socket s multicast skupinami `RTMGRP_LINK`,
  `RTMGRP_IPV4_IFADDR`, `RTMGRP_IPV4_ROUTE` (`AsyncFd`). Jakákoli událost =
  okamžitý rescan; bez netlinku (nebo při výpadku) jede polling každý health
  tick.
- **stav bez iwd**: IPv4 adresy/předpony přes `getifaddrs`, default gateway
  podle rozhraní z `/proc/net/route` (musí být `RTF_UP|RTF_GATEWAY`, bere se
  nejnižší metrika), ovladač z `/sys/class/net/<iface>/device/driver`.
  Rozhraní, které není `IFF_UP`, se bere jako nepřítomné.
- **párování** (`spojka-core::detect::match_link`, `match_score`):
  - **číslo rozhraní není identita.** Jádro může po restartu/strčení USB
    prohodit `wlan5` a `wlan6`. `*_iface` je proto jen preference; kandidát se
    hledá mezi všemi pozorovanými rozhraními a rozhoduje skóre:
    - přesná shoda `*_iface` (nejlepší, skóre 0; pokud je zadaná i gateway a
      nesedí, je to slabší kandidát se skóre 2, aby vyhrálo jiné rozhraní se
      správnou gateway);
    - jiné jméno než `*_iface`, ale shoda `*_ssid` (a iwd SSID skutečně hlásí)
      nebo shoda statické `*_gateway` (skóre 1);
    - při shodném skóre rozhoduje pořadí pozorování (stabilní sort).
  - **SSID je stabilní identita Wi-Fi.** Když je `wifi_ssid`/`mobile_ssid`
    zadané a iwd hlásí jiné SSID (nebo stanice není připojená), rozhraní se
    odmítne i kdyby jeho jméno sedělo na `*_iface`; když iwd D-Bus vůbec nejde
    (nebo rozhraní není iwd-managed, např. statický netns test), důvěřuje se
    nakonfigurovanému rozhraní.
  - staticky `*_iface` + `*_gateway` → gateway/subnet z configu (subnet se
    doplní z adresy, když v configu není); `*_iface` bez gateway → gateway/subnet
    ze systému;
  - mobil bez `mobile_iface` → USB tethering podle ovladače (`rndis_host`,
    `cdc_ncm`, `cdc_ether`, `ipheth`, skóre 0), druhé Wi-Fi rozhraní připojené
    na `mobile_ssid` (skóre 1), nebo iPhone subnet `172.20.10.0/28` (skóre 2);
  - bez `*_iface` i bez SSID/ovladače linka neexistuje (žádné hádání).
- Pro auto-detekci gateway je potřeba default route dané linky v `main` (tu
  drží `systemd-networkd`). Bez gateway linka není „ready“.

### Health checky
- Každé 3 s (v testech `SPOJKA_HEALTH_INTERVAL_MS`, jen testovací knob) TCP
  connect z `TcpSocket::new_v4()`, `SO_BINDTODEVICE` = rozhraní linky,
  `SO_MARK` = health mark (0x53500001/2), cíle `1.1.1.1:443` a `8.8.8.8:443`
  souběžně, timeout `min(interval, 1 s)`. Zdravá je linka, když se podaří
  aspoň jeden cíl. Bind k rozhraní + health mark zajistí, že test jde opravdu
  přes danou linku (ip rule health priority → tabulka 101/102).
- 3 po sobě jdoucí neúspěchy → linka `failed`; 5 po sobě jdoucích úspěchů →
  zpět `active`. Zmizení rozhraní/SSID (netlink) → okamžitě `absent`.
  Nově objevená linka za běhu začíná jako `failed` a čeká na 5 úspěchů;
  při startu se přítomné linky považují rovnou za zdravé (jako fáze 2).
- Po startu i po probuzení ze spánku se každý tick dělá plný rescan (adresy,
  routy, iwd), takže změny po suspend/resume se do 3 s projeví.

### Reconcile (přepínání za běhu)
- Routes v tabulkách 101/102 a `ip rule` (link + health) drží démon pro
  **všechny přítomné** linky, i pro `failed` — health check mrtvé linky musí
  mít kam routovat, aby se mohla vrátit. Při zmizení rozhraní se jeho pravidla
  a tabulka hned uklidí.
- nft tabulka se generuje jen pro **aktivní** linky podle režimu
  (`Policy::render_nft_for`), atomicky přes `destroy table` + recreate:
  - `both` = všechny zdravé linky (obě → proložená map s `numgen inc`, jedna
    → konstantní mark);
  - `backup` = Wi-Fi, když je zdravá, jinak mobil (mobil se v nft vůbec
    neobjeví, dokud Wi-Fi žije);
  - `wifi` = jen zdravá Wi-Fi; `mobile` = jen zdravý mobil.
  Když podle režimu není aktivní žádná linka, nft tabulka se smaže (provoz jde
  systémovým `main`), ale routes/rules/sysctl zůstanou kvůli health checkům;
  jakmile se linka vrátí, nft se znovu nasadí. Po změně režimu se spojení
  vyřazené linky ukončí stejnou cestou jako po výpadku.
- Když linka přestane být aktivní, spojení s jejím `ct mark` se ukončí:
  primárně se přečte `/proc/net/nf_conntrack`, najdou se TCP záznamy s
  `mark=<mark>` a pro každý se zavolá `ss -K -t state established src … sport
  = :… dst … dport = :…`. Když conntrack nejde přečíst (rootless netns),
  fallback je `ss -Htn state established` a kill všech spojení na veřejné
  cíle (lokální/privátní cíle se nechávají). Fallback je označený `shortcut:`
  v `connections.rs`.
- **Přechod z neaktivního stavu (žádná aktivní linka → aspoň jedna):**
  `reconcile()` zavolá `connections::kill_unmarked_connections()` a ukončí
  veřejná TCP spojení s `ct mark = 0` (vznikla, když Spojka nebyla aktivní —
  před startem/po `off`/během výpadku obou linek — a zůstala by navždy na
  systémové default routě `main`, tedy jen na jedné lince). Aplikace se
  připojí znovu a nové spojení už dostane mark podle mapy. Lokální/privátní
  cíle se nechávají. (Spojení vytvořená v době, kdy byla zdravá jen jedna
  linka, mají její mark a zůstávají na ní — to je záměr „spojení drží linku“;
  nová spojení se po návratu druhé linky zase střídají.)
- `off` odpojí automatiku (démon zůstane běžet, socket odpovídá, health loop
  jen sleduje přítomnost linek a nic neaplikuje), `on` znovu aplikuje (režim
  `both`) a přítomné linky nastartuje jako zdravé. `mode <režim>` při vypnutém
  démonu Spojku zapne v daném režimu, při zapnutém jen přepne a přepočítá
  pravidla.
- **Odpojení a dočasná routa (`leave`):** `leave wifi|mobile` nejdřív udělá
  `cleanup_network` (nft, ip rule, tabulky 101/102, sysctl, případnou starou
  leave routu), takže po Spojce nezůstanou žádná pravidla, a pak přidá do
  `main` default routu `via <gw> dev <iface> metric 5` (`LEAVE_METRIC`).
  Do `/run/spojka/leave` zapíše `iface gateway`. Po dobu vypnutí démon každý
  tick sleduje vybranou linku: když se změní iface/gw, routu přesune; když
  linka zmizí, routu i soubor smaže a vrátí se k systémovému routování.
  `leave system` jen uklidí a žádnou routu nepřidá. Stejnou routu (metric 5)
  maže `cleanup_network`, `rescue.sh` a `--cleanup`.
- **Notifikace a veřejná IP (fáze 4):** démon jen vrací stav; `spojka-tray`
  ho čte 1×/s, `spojka-core::events::NoticeTracker` z přechodů stavu pozná
  připojení mobilu (notifikace s tlačítkem „Spojit“ → `on`), failover
  (ztráta aktivní linky v daném režimu) a výpadek obou linek; změna režimu
  nebo vypnutí uživatelem notifikaci nevyvolá. Když jsou obě linky aktivní,
  tray každých 30 s porovná veřejnou IP přes `curl --interface` a při shodě
  upozorní jednou pro danou dvojici IP.
- DNS: `/etc/resolv.conf` se nemění; `systemd-resolved` už má per-link DNS a
  fallback přes obě linky. Pokud by v budoucnu bylo potřeba něco měnit, jen
  po domluvě drop-inem `resolved.conf.d`.

## Koexistence se systemd-networkd

`systemd-networkd` ve výchozím nastavení (`ManageForeignRoutingPolicyRules=yes`,
`ManageForeignRoutes=yes`) při rekonfiguraci linky maže cizí `ip rule` a routes.
Balíček proto instaluje `/etc/systemd/networkd.conf.d/10-spojka.conf` s oběma
volbami `no`. Navíc je `add_link_rules` idempotentní (EEXIST je úspěch),
`reconcile` re-assertuje pravidla všech přítomných linek a netlink watcher
sleduje `RTMGRP_IPV4_RULE` (a `RTMGRP_IPV4_ROUTE`), takže případné smazání
pravidel/route cizím správcem se samo opraví.

## Bezpečnostní hranice

- `spojkad` běží jako systemd služba `root:spojka` jen s `CAP_NET_ADMIN` a
  `CAP_NET_RAW` (`CapabilityBoundingSet` + `AmbientCapabilities`,
  `NoNewPrivileges=true`).
- Unix socket `/run/spojka/spojka.sock` (0660, `root:spojka`), skupina
  `spojka` (socket zdědí skupinu ze setgid adresáře `/run/spojka` 2775,
  který vytvoří systemd přes `RuntimeDirectory=`), jen pevně dané
  příkazy (žádný shell, žádné volné argumenty).
- `spojka-core::rules` validuje názvy rozhraní před vložením do nft (allowlist
  ASCII alfanumerika + `._-`, max 15 znaků) — jinak by šlo o nft injection.
- GUI nikdy neběží jako root.

## Kdo co uklízí

| Změna | Kdo ji udělá | Kdo ji uklidí |
|---|---|---|
| nft tabulka `inet spojka` | `spojkad` (`nft -f -`) | `spojkad` při vypnutí, `rescue.sh` (`nft delete table inet spojka`) |
| `ip rule` 1101/1102/2101/2102 | `spojkad` (`ip rule add …`) | `spojkad`, `rescue.sh` (`ip rule del priority …`) |
| `ip route` v tabulkách 101/102 | `spojkad` (`ip route replace …`) | `spojkad`, `rescue.sh` (`ip route flush table …`) |
| sysctl `rp_filter` / `src_valid_mark` | `spojkad` | `spojkad` (uložené hodnoty), `rescue.sh` |
| default route `metric 5` po `leave` | `spojkad` (`ip route replace`) | `spojkad` (změna/zmizení linky, `on`, `off`, `leave system`), `rescue.sh` |
| `/run/spojka/*` (sysctl, `leave`, socket) | `spojkad` | `spojkad`, `rescue.sh` (`rm -rf /run/spojka`) |
| systemd stop stav | — | `ExecStopPost=/usr/bin/spojkad --cleanup` (stejný úklid jako `rescue.sh` bez restartu iwd/networkd) |

## Balení, systemd a autostart (fáze 5)

- `PKGBUILD` v kořeni repa, `pkgver=0.1.0`, `license=('MIT')`,
  `backup=('etc/spojka/spojka.conf')`, `install='spojka.install'`
  (`install=` je skalární atribut, ne pole — makepkg jinak spadne).
- `source=()` je prázdné a `build()`/`package()` pracují nad `$startdir`
  (aktuální pracovní strom), takže `makepkg -f` staví rovnou to, co je v repu
  bez klonování a bez commitu. Pro veřejný build lze přepnout na
  `source=("git+https://…")` a buildovat v `$srcdir/$pkgname`.
- `depends` odpovídají `ldd` release binárek (glibc/gcc-libs, font/image
  knihovny Slintu, `dbus` kvůli notify-rust, `systemd-libs`, `iproute2`,
  `nftables`, `bash`, `iwd`); `makedepends=('cargo')` (rustup poskytuje
  `cargo` i `rust`). `optdepends`: `curl`, `xfce4-notifyd`, `xfce4-panel`,
  `xfce4-genmon-plugin`.
- `options=('!strip' '!debug')`: release profil už má `strip = true` a žádné
  debuginfo; bez toho makepkg/fakeroot jen hlásí `gdb-add-index: No debugging
  symbols` (a zbytečně by se pokoušel strippovat).
- Obsah balíčku:
  `/usr/bin/{spojkad,spojka,spojka-tray,spojka-rescue}`,
  `/usr/lib/systemd/system/spojkad.service`,
  `/usr/share/applications/spojka.desktop` (`Exec=spojka --show`),
  `/etc/xdg/autostart/spojka-tray.desktop` (`OnlyShowIn=XFCE;`, tray se
  spustí po XFCE přihlášení; není to user systemd unit, aby nevznikaly
  duplicitní ikony),
  `/etc/spojka/spojka.conf` (šablona s komentáři, bez skutečných SSID),
  `/usr/share/doc/spojka/*`.
- `spojkad.service`: `Type=simple`,
  `ExecStart=/usr/bin/spojkad --config /etc/spojka/spojka.conf`,
  `ExecStopPost=/usr/bin/spojkad --cleanup`, `Restart=on-failure`,
  `RestartSec=2`, `RuntimeDirectory=spojka`, `RuntimeDirectoryMode=2775`,
  `Group=spojka`, `CapabilityBoundingSet`/`AmbientCapabilities` jen
  `CAP_NET_ADMIN CAP_NET_RAW`, `NoNewPrivileges=true`,
  `After=network.target iwd.service systemd-networkd.service`,
  `WantedBy=multi-user.target`. Žádné `ProtectSystem=`/`ProtectKernelTunables=` —
  démon potřebuje zapisovat `/proc/sys/net/ipv4/conf/*/{rp_filter,src_valid_mark}`
  (ukládá a vrací původní hodnoty). `RuntimeDirectory` systemd uklidí až po
  `ExecStopPost` (default `RuntimeDirectoryPreserve=no`), takže `--cleanup`
  ještě stihne přečíst `/run/spojka/sysctl/`.
- `spojkad` při startu volá `prepare_run_dir`: adresář nastaví na 2775 a
  zkusí `chown(0, gid spojka)` (to bez `CAP_CHOWN` tiše selže, ale systemd už
  adresář vytvořil jako `root:spojka`); socket pak vytvoří s mode 0660 a
  zdědí skupinu `spojka`. Skupina `spojka` musí existovat před startem služby.
- `spojka.install`: `post_install`/`post_upgrade` založí systémovou skupinu
  `spojka` (`getent group spojka || groupadd --system spojka`) a vypíše kroky
  (upravit config, `gpasswd -a "$USER" spojka`, `systemctl enable --now
  spojkad.service`); službu sám nezapíná (uživatel musí nejdřív upravit
  config). `pre_remove` zastaví službu a zavolá `spojkad --cleanup`; skupinu
  ani `/etc/spojka/spojka.conf` nemaže.

## `spojkad` (fáze 2–4)

- Tokio `current_thread` runtime, bez clap/tracing (ruční parsování CLI, `eprintln!`).
- CLI: `--config PATH` (default `/etc/spojka/spojka.conf`), `--run-dir PATH`
  (default `/run/spojka`), `--socket PATH` (default `<run-dir>/spojka.sock`),
  `--test SECONDS` (aplikuj, po N s vše vrať a skonči), `--cleanup` (ukliď
  zbytky a skonči), `--help`.
- Spuštění: vytvoří run-dir, zjistí přítomné linky (netlink/getifaddrs +
  iwd D-Bus), uloží původní sysctly do `<run-dir>/sysctl/<key>`, nastaví
  Spojka sysctly, přidá routes do tabulek 101/102 a `ip rule`, atomicky
  aplikuje nft (`destroy table` + `table`). Při chybě provede rollback
  (`cleanup_network`) a skončí s chybou. Když při startu není přítomná žádná
  linka, démon dál běží se socketem a čeká, až se nějaká objeví (až po
  5 zdravých checkech ji zapne). `--test` jen přidá časovač na úklid.
- Socket: `<run-dir>/spojka.sock`, mód `0660`. Run-dir se při existenci skupiny
  `spojka` nastaví na `root:spojka` + setgid `2775`, aby socket skupinu zdědil
  (funguje i bez `libc`/chown závislosti — `std::os::unix::fs::chown` + parse
  `/etc/group`). Bez skupiny (netns test) zůstane vlastník procesu a mód 0660.
- Protokol: jeden řádek na dotaz, odpověď JSON + `\n` (typy a parsování jsou
  v `spojka-core::ipc`, klient `request()` s 2s timeouty; `SPOJKA_SOCKET` umí
  cestu přebít pro testy):
  - `status` → `{"ok":true,"enabled":bool,"applied":bool,"reject_ipv6":bool,"mode":"both|backup|wifi|mobile","leave":"wifi|mobile"|null,"links":[{id,iface,gateway,subnet,table,mark,weight,healthy,state,failures,successes,latency_ms}]}`
    (`state` = `active` / `failed` / `absent`, `iface` je `null` když linka
    není přítomná, `latency_ms` je `null` bez úspěšného probe, `applied` říká,
    zda je nasazená nft tabulka)
  - `on` → aplikuj režim `both` (idempotentně `"already on"`)
  - `off` → `cleanup_network` (socket a run-dir zůstávají, démon běží dál)
  - `mode both|backup|wifi|mobile` → přepni/zapni režim (`"already mode …"`
    když už běží)
  - `leave system|wifi|mobile` → úklid + volitelná dočasná routa metric 5
    (`"left on wifi"` / `"left on mobile"` / `"left to system"`)
  - cokoli jiného → `{"ok":false,"error":"unknown command"}`
- Signály SIGTERM/SIGINT: `cleanup_network`, smazání socketu a run-diru (jen
  pokud je prázdný; `rm -rf` na cizí cestu se nedělá), exit 0.
- `--test N`: po N sekundách stejný úklid jako signál, exit 0.
- `--cleanup`: `cleanup_network` + smazání socketu a run-diru (pro `ExecStopPost=`
  a úklid po `SIGKILL`/pádu; systémový `rescue.sh` navíc restartuje služby).
- `cleanup_network` je idempotentní a maže jen vlastní objekty: `nft delete
  table inet spojka`, `ip rule del priority` 1101/1102/2101/2102 (IPv4+IPv6,
  dokud něco maže), `ip route flush table 101/102` (IPv4+IPv6), dočasnou leave
  routu podle `<run-dir>/leave`, obnova sysctl z `<run-dir>/sysctl/`, smazání
  `<run-dir>/sysctl/`.

### Konfigurace (fáze 2–4)

Jednoduchý `key = value` soubor (`#` komentáře), viz `examples/spojka.conf`:
`wifi_iface`, `wifi_ssid`, `wifi_gateway`, `wifi_subnet`, `wifi_weight`,
`mobile_*`, `reject_ipv6`. Blok linky musí mít aspoň `iface` nebo `ssid`
(u mobilu stačí být přítomný blok a linka se detekuje podle USB ovladače /
iPhone subnetu); `gateway` a `subnet` vyžadují `iface`; váhy default 50;
`reject_ipv6` default true; neznámé/duplicitní klíče jsou chyba. Statický
režim (`iface` + `gateway`) zůstává kvůli netns testům a ručnímu vynucení.
**`*_iface` je jen preference, ne pevná vazba** — když se po restartu změní
číslo `wlanX`, linka se najde podle SSID nebo (ve statickém režimu) podle
gateway; viz párování výše.

### Důležitá past: output hook běží až po prvním route lookupu

Netfilter `output` (i `type route`) se vykoná až **po** prvním route lookupu.
Když v hlavní tabulce `main` neexistuje žádná default route, spojení selže
`ENETUNREACH` ještě před tím, než se stihne nastavit `fwmark` (netns test to
odhalil: bez main defaultu nešlo spojení vůbec navázat, nft countery byly 0).
Na reálném stroji `systemd-networkd` drží default route v `main` (metrika 600
pro wlan5, mobil 700), takže první lookup projde, output chain značku nastaví
a packet se reroutuje do tabulky 101/102. Pro výpadky (fáze 3) to znamená:
po odebrání jedné linky musí v `main` zůstat default přes živou linku (což
networkd udělá sám), případně démon doplní fallback.

## Crates a klientské části (fáze 4)

- `spojka-core` — čisté funkce a typy (bez I/O): pravidla, config, detekce
  linek, IPC typy/klient, notifikační stavový automat. Jediné externí
  závislosti jsou `serde`/`serde_json` kvůli IPC.
- `spojkad` — systemd služba, `tokio` current_thread, `zbus`/netlink, omezená
  capability, socket pro klienty.
- `spojka-tray` — uživatelská relace, `ksni` 0.4 (`StatusNotifierItem` pro
  XFCE systray) a `notify-rust` (libnotify přes systémový `libdbus`; feature
  `d` místo výchozího `zbus`, aby se nepletly dvě verze zbusu s ksni).
  Ikona je 22×22 ARGB kruh zelený (obě aktivní), oranžový (jedna), červený
  (žádná aktivní), šedý (vypnuto / démon neběží). Menu: stav, Otevřít Spojku
  (spustí `spojka --show`), Spojit/Odpojit, Režim (checkmark položky),
  Odpojit a nechat na systému, Ukončit tray. Klik na ikonu otevře GUI.
  Notifikace: mobil připojen (akce „Spojit“ posílá `on`), failover/výpadek,
  obě linky dole, stejná veřejná IP. Když notifikace selže, log napoví
  zkontrolovat `xfce4-notifyd`.
- `spojka` — Slint 1.19 GUI (`default-features=false`: `std`,
  `backend-winit-x11`, `renderer-software`, `compat-1-2`) + CLI podpříkazy
  `status`, `on`, `off`, `mode …`, `leave …`; bez argumentu/`--show` otevře
  okno 380×560. Tmavý/světlý motiv podle `SPOJKA_THEME` / `GTK_THEME` /
  XFCE `Net/ThemeName`; karty Wi-Fi/Mobil (stav, rozhraní, ping, rychlosti,
  spotřeba z `/proc/net/dev`), celková rychlost, graf 60 s, přepínač režimu,
  velké Spojit/Odpojit a dialog „Na čem chceš zůstat?“. Poller čte socket
  1×/s v samostatném vlákně; okno aktualizuje přes `upgrade_in_event_loop`
  a po zavření okna celý proces skončí. GUI/tray nikdy jako root.
- Budoucí fáze 6: `spojka diag`/`spojka panel` (genmon modul), pojistky,
  diagnostika a další funkce ze zadání.

Cíl spotřeby: démon < 10 MB RSS, tray < 10 MB, GUI < 40 MB. Release profil:
`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `strip = true`,
`panic = "abort"`.
