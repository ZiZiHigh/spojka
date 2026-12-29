# Vývojový deník

Chronologický záznam toho, co se dělalo, co nešlo a jak se to opravilo.
Slouží i jako podklad pro příspěvky na GitHub.

## 2026-12-28 — fáze 0: průzkum

- Přečteno zadání `~/Desktop/spojka.txt` (Spojka, Arch Linux, XFCE/X11, iwd,
  bez NetworkManageru).
- Provedeno jen čtení (bez sudo, bez změn sítě):
  - `iwctl device list`: zpočátku jen `wlan5` (TP-Link TL-WN822N, RTL8192EU),
    později uživatel připojil i `wlan6` (TP-Link AR9271, ath9k_htc).
  - `ip -j addr/route/rule`, `resolvectl status`, `/etc/resolv.conf` (stub),
    `/etc/systemd/network/20-*.network`, `/etc/iwd/` (prázdné).
  - `systemd-networkd` dělá DHCP (iwd jen asociaci), `systemd-resolved` DNS.
  - XFCE 4.20.9, systray plugin běží, genmon plugin obsazen `iwd-applet --genmon`.
  - jádro 7.3.10, nft 1.1.7, rust 1.100.1, `unshare -rn` funguje.
- **Past nalezena:** navrhovaný `20-spojka-usb.network` by se neuplatnil,
  protože `20-ethernet.network` (`Type=ether`, `Kind=!*`) matchuje USB tethering
  a je abecedně dřív → musí být `10-spojka-usb.network` s metrikou 700.
- **Past nalezena:** obě Wi-Fi linky mohou mít stejný subnet (domácí router
  i hotspot); do každé routovací tabulky proto patří i subnet route.
- **Past nalezena:** `wlan6` se v 16:19 sám připojil na `DomaciWiFi` (stejná síť
  jako wlan5) a v 16:21 ztratil carrier → zařízení je funkční, jen se musí
  použít pro druhý zdroj/hotspot.
- **Chybějící věci:** `usbmuxd` (iPhone — uživatel neřeší), `iw` binárka
  (nepotřebná), `clang`, `jq`, `shellcheck`.
- **Git:** globální identita prázdná; repo-local použita identita
  `ZiZiHigh <ZiZiHigh@users.noreply.github.com>` (stejně jako v `~/iwd-xfce`).
- Uživatel rozhodl: dokumentovat vše, genmon modul si do panelu (pravý dolní
  roh) umístí sám, iPhone neřešit.

## 2026-12-28 — fáze 1: spojka-core + rescue.sh

### Ověřování nft syntaxe v netns (pokusy před psaním kódu)
- Ruční test nft pravidel v `unshare -rn` s dummy rozhraními `wlan5`/`wlan6`.
- **Chyba:** první test `nft -f -` selhal se `syntax error, unexpected '}'`
  → v heredocu chyběl středník/nový řádek za posledním příkazem řetězu
  (`meta mark set ct mark` bez `;`). Opraveno vícřádkovým zápisem; generátor
  každý příkaz ukončuje novým řádkem.
- **Zjištění:** `destroy table inet spojka` funguje i když tabulka neexistuje
  (nft 1.1.7) a v jednom `nft -f` je nahrazení atomické → použito v generátoru.
- **Chyba:** `ip route replace default via 192.168.88.1 dev wlan6 table 102`
  v dummy netns bez adres selhal (`Nexthop has invalid gateway`). S adresami na
  rozhraní prošlo; ověřeno i `ip route get 1.1.1.1 mark 0x102` → vybere
  `wlan6` a zdrojovou adresu `192.168.88.29`.

### Implementace
- Založeno cargo workspace `~/Projekty/spojka` (edition 2024, rust 1.100).
- `crates/spojka-core/src/rules.rs`:
  - `LinkId` (Wifi/Mobile), `Ipv4Net`, `RouteLink`, `Policy`, `PolicyError`.
  - `Policy::render_nft()` — atomický nft skript (output/prerouting/postrouting,
    map marks s váhami, lokální rozsahy, `meta mark != 0 return`, volitelný
    IPv6 reject).
  - `Policy::ip_rule_args()` / `ip_route_args()` — argumentové vektory pro `ip`.
  - validace: počet linek, duplicity, prázdné/nekorektní názvy rozhraní
    (ochrana proti nft injection), nulové váhy, prefix 0..=32.
- **Chyba při testech:** `LinkId::mark()` vracelo `table()` (101/102 desítkově),
  ale testy/dokumentace čekaly `0x101`/`0x102`; `ip rule` i nft tak měly
  jinou značku než plán. Opraveno na `0x100 | (table - 100)`.
- **Varování clippy:** `weighted_ranges` vracelo zbytečně dvojici stejných čísel
  → přejmenováno na `weighted_split() -> u32`; odstraněna zbytečná `mut`
  a nepoužitá `[workspace.dependencies]`.
- `scripts/rescue.sh`: root-only úklid (stop spojkad, nft delete table,
  ip rule del priority 1101/1102/2101/2102 pro IPv4 i IPv6, flush tabulek
  101/102, obnova sysctl z `/run/spojka/sysctl/`, `rm -rf /run/spojka`,
  restart `iwd` + `systemd-networkd`). Ověřeno `bash -n`.
- Testy: 10 unit testů v `rules.rs` + integrační `tests/nft_syntax.rs`
  (validace vygenerovaného skriptu přes `unshare -rn nft -c -f -`, 3 varianty).
  `cargo test --all` zelené, `cargo clippy --all-targets -- -D warnings` čisté.

### Poznámky na příště (fáze 2)
- `spojkad` musí ukládat původní sysctl hodnoty do `/run/spojka/sysctl/`
  přesně ve formátu, který `rescue.sh` očekává (`<dotted.key>` → hodnota).
- Socket `/run/spojka/spojka.sock`, systémová skupina `spojka` — instalace
  vyžaduje root, připravit příkazy pro uživatele.
- Před ostrým testem na uživatelské síti napsat `tests/netns.sh` (dvě falešné
  linky s `tc netem`, testovací server) a až pak požádat o sudo.

## 2026-12-28 — fáze 2: spojkad + netns testy

### Implementace
- `spojka-core`:
  - `config.rs` — parser `key = value` configu (`wifi_*`, `mobile_*`,
    `reject_ipv6`), validace párů iface+gateway, vah, CIDR, allowlist názvů
    rozhraní; 3 nové testy (celkem 15 unit + 2 nft syntax).
  - `ipc.rs` — pevné příkazy socketu `status` / `on` / `off`, 2 testy.
  - `rules::valid_iface` zveřejněno pro config.
- `spojkad` (tokio current_thread, features jen `rt, net, io-util, macros,
  signal, time`; `serde_json`):
  - ruční CLI: `--config`, `--run-dir`, `--socket`, `--test N`, `--cleanup`,
    `--help`.
  - start: uloží původní sysctly (`all.rp_filter`, `default.rp_filter`,
    `all.src_valid_mark`) do `<run-dir>/sysctl/<dotted.key>`, nastaví nové,
    přidá route do tabulek 101/102, atomicky aplikuje nft, přidá `ip rule`;
    při chybě rollback.
  - socket `<run-dir>/spojka.sock` mód 0660; run-dir `2775` + `chown
    root:spojka`, když skupina existuje (parse `/etc/group`, std chown).
  - `status` vrací JSON, `on`/`off`, neznámé příkazy odmítnuty.
  - SIGTERM/SIGINT/`--test` úklid + smazání socketu a prázdného run-diru.
  - `--cleanup` pro úklid po pádu / `ExecStopPost=`.
- `tests/netns.sh` (rootless, sám se re-execne přes `unshare -rn`):
  veth páry wlan5/wlan6 ↔ srv5/srv6 (server v `unshare -n` netns), tc tbf +
  netem 100 Mbit, TCP server na simulované 1.1.1.1:18080, 30 souběžných
  spojení, ověření rozdělení, off/on, SIGTERM, `--test 2`, SIGKILL +
  `--cleanup`. **100 kontrol.**
- Naměřeno: `spojkad` RSS 3 320 kB (debug build), 2 492 kB (release build),
  binárka 487 kB. Cíl < 10 MB splněn.

### Chyby a opravy
1. **Netns test: `CONNECT FAIL: OSError(101, 'Network is unreachable')`.**
   nft countery byly 0 → output chain vůbec neviděl pakety. Příčina:
   netfilter output hook se vykoná **až po prvním route lookupu**; v netns
   chyběl v `main` default, takže connect selhal ještě před značkováním.
   Na hostu `main` default drží systemd-networkd, takže tam to funguje. Oprava
   testu: přidána `ip route add default via 10.10.1.1 dev wlan5 metric 600`
   (napodobuje networkd). Zdokumentováno v ARCHITECTURE.md jako past i pro
   výpadky ve fázi 3.
2. **Ladicí skript: `OSError: [Errno 19] No such device` při `SO_MARK`.**
   V Pythonu jsem omylem použil konstantu 25 místo 36 (`SO_MARK` = 36).
   Opraveno, ověřeno, že `SO_MARK` 0x101 projde přes health/ip rule.
3. **Ladicí skript rozbitý vnořeným heredoc přes shell** (`cat <<'EOF'`
   obsahoval další `<<EOF`/`EOF`). Skript se rozpůlil a zbytek se pustil v
   host shellu, ale jen selhaly permission-denied příkazy; žádná změna
   systému. Ponaučení: delší skripty psát přes write tool, ne shell heredoc.
4. `\[workspace.dependencies\]` warning z fáze 1 vyřešen (závislost je přímo
   ve `spojkad/Cargo.toml`).

### Ověřeno
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all`
  (15 + 2 testů).
- `./tests/netns.sh` 100/100 PASS (debug i release binárka).
- `cargo build --release -p spojkad` OK (release profil s lto/strip/abort).
- Na hostu jsem nic nespustil, sudo jsem nepoužil, git zůstává jen lokální.

## 2026-12-28 — fáze 3: detekce linek a health failover

### Kontrola `~/iwd-xfce` (dotaz uživatele na konflikt)
- `iwd-applet` je bezstavový genmon (`--genmon` jen přečte stav a vypíše XML),
  žádný démon tam neběží; `iwd-gui` registruje D-Bus agenta jen po dobu
  připojování. Spojka bude iwd jen **číst** (žádný agent, žádné připojování),
  takže se s iwd-appletem ani iwd-gui nepere. Jediné společné místo je panel
  (genmon plugin), kam později přibude modul Spojky vedle stávajícího.
- V `~/.config/autostart` je navíc `nm-applet.desktop`, ale NetworkManager
  neběží; nesouvisí se Spojkou.

### Implementace
- `spojka-core`:
  - `config.rs`: `LinkConfig` má `iface/gateway/subnet` jako `Option` + nový
    `ssid`; blok linky stačí s `iface` nebo `ssid` (mobil může být jen
    `mobile_weight` blok a detekuje se podle ovladače/subnetu). Statický
    režim (iface+gateway) zůstal. 5 config testů.
  - `detect.rs`: `Observed` + `match_link` (statický config, auto gateway,
    shoda SSID + odmítnutí iwd-managed bez SSID, tether ovladače, iPhone
    `172.20.10.0/28`, preference USB před hotspotem) + 4 testy.
  - `rules.rs`: `Policy::render_nft_for(active_ids)` vygeneruje nft jen pro
    zdravé linky, map `numgen` zmizí při jedné lince; test přidán (celkem 23
    unit + 2 nft syntax).
- `spojkad`:
  - `iwd.rs`: read-only `net.connman.iwd` přes zbus 6.9 (features jen
    `tokio, proxy, object-manager`, default features vypnuté) — stanice a
    SSID; timeout 800 ms; chyba se zaloguje jednou a statický iface funguje
    dál. `zbus` se přeložil jako 6.9.0 (Cargo `"6.8"`), `Builder::destination`
    a `.path` jsou v 6.9 nefallibilní.
  - `detect.rs`: getifaddrs (UP + IPv4 + prefix), `/proc/net/route` (default
    gateway podle iface, nejnižší metrika), `/sys/class/net/<if>/device/driver`,
    netlink watcher (`RTMGRP_LINK|RTMGRP_IPV4_IFADDR|RTMGRP_IPV4_ROUTE`,
    `AsyncFd::register`), TCP health probe (`TcpSocket`, `bind_device` +
    `SO_MARK` health mark, oba cíle `1.1.1.1:443`/`8.8.8.8:443` souběžně).
  - `connections.rs`: po výpadku najde v `/proc/net/nf_conntrack` TCP záznamy
    s daným `mark=` a ukončí je `ss -K` přes celý 4-tuple filter; fallback při
    nečitelném conntracku (rootless netns) přes `ss -Htn state established`
    a kill veřejných cílů. Parsovací testy.
  - `main.rs`: `Daemon` drží stav linek (`present/healthy/fails/oks`), `status`
    přidává `applied`, `healthy`, `state` (`active/failed/absent`), `failures`,
    `successes`. Reconcile drží routes+ip rules pro všechny přítomné linky
    (i failed, kvůli health probe) a nft jen pro zdravé; když není zdravá
    žádná, smaže nft, ale nechá pravidla/sysctls; když zmizí rozhraní, uklidí
    jeho pravidla a tabulku. 3 neúspěchy → failed, 5 úspěchů → zpět; nová
    linka za běhu čeká na 5 úspěchů, při startu jsou přítomné rovnou aktivní.
    `off` vypne automatiku (health loop jen sleduje přítomnost), `on` znovu
    aplikuje. Health interval default 3000 ms, v testu
    `SPOJKA_HEALTH_INTERVAL_MS=200` (jen testovací knob).
  - Suspend/resume: bez logind hooku; každý tick dělá plný rescan a netlink
    eventy po probuzení stav srovnají (do 3 s).
- `tests/netns.sh`: health server na `0.0.0.0:443` (server netns má na `lo`
  i `8.8.8.8/32`), server drží `b"hold"` spojení 3 s; nové testy: výpadek
  mobilu `tc netem loss 100%` → nft jen wifi, `ip rule`/route pro mrtvou
  linku zůstane, 10 nových spojení jen přes wifi, log „killing“, návrat po
  5 úspěších; `ip link set wlan6 down` → okamžité odstranění pravidla a
  vyprázdnění tabulky 102, `up` → návrat; výpadek obou linek `loss 100%` →
  nft zmizí, `applied:false`, health pravidla + sysctl zůstanou, obnova →
  nft zpět. **185/185 PASS** (debug i release).
- Docs: README, ARCHITECTURE, DEVELOPMENT, TROUBLESHOOTING, examples config.

### Chyby a objevy
1. **Opakovaná chyba s vnořeným heredoc** při editaci `tests/netns.sh`:
   python skript poslaný přes `python3 - <<'PY'` obsahoval v řetězci další
   `PY` (konec server.py), takže se heredoc ukončil dřív a zbytek se pustil
   v host shellu. Všechny příkazy jen spadly na permission denied / neznalost
   příkazu, žádná změna systému (sudo neběží). Ponaučení je stejné jako
   minule: delší skript psát přes write tool do souboru a spustit soubor.
2. **Endianita gateway z `/proc/net/route`**: hodnota je hex v little-endian
   pořadí (`0101A8C0` = 192.168.1.1). `u32::from_le` na LE stroji nic
   neudělá (identita) → vzniklo `1.1.168.192`. Oprava `gw_raw.swap_bytes()`
   + unit test.
3. **`nft list` formátuje marky na 8 hex číslic** (`0x00000101`), generovaný
   skript má `0x101`. Testovací needle `ct mark set 0x00000101` navíc
   falešně matchoval v `prerouting` chainu i u dvou linek (tam je
   `iifname "wlan5" ct state new ct mark set 0x00000101`). Oprava: čekat na
   zmizení `numgen random mod 100` (`wait_for_nft_without`), ne na substring
   marku; `meta mark` v masquerade testu porovnávat s padded tvarem.
4. **`ss -K dev <iface>` nefunguje** na zabindované sockety (filter `dev`
   přijme, ale socket nemá `SO_BINDTODEVICE`, takže nic nezabije; ověřeno v
   netns na loopbacku). Proto se používají 4-tuple filtry z conntracku podle
   `ct mark`; mark na conntrack záznamu je od nft `ct mark set` (decimal
   `mark=257/258` v `/proc/net/nf_conntrack`).
5. **Rootless netns neumí číst `/proc/net/nf_conntrack`** (DAC: soubor je
   root:root 0640 a userns root není host root) → fallback `ss -Htn` +
   zabití veřejných spojení. Na ostrém hostu běží démon jako root, takže
   primární cesta s conntrackem bude dostupná; v testu se ověřil fallback
   (log „killing … connection(s)“ a `ss -K` přes `src/sport/dst/dport`).
6. **`/sys/class/net` je v netns vidět globálně** (host `wlan5`/`wlan6`),
   proto se přítomnost a adresy čtou přes `getifaddrs` (netns-aware), ne
   enumerací sysfs. Netns test navíc statický config bez SSID → iwd D-Bus se
   vůbec nevolá (`needs_iwd=false`), takže se reálný hostí wlan5 neplete.
7. **Clippy `useless_conversion`** na `u32::from(ifa.ifa_flags)` (na Arch
   libc už má `ifa_flags: u32`) — odstraněno.

### Ověřeno
- `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test
  --all` (23 + 2 + 4 testů).
- `./tests/netns.sh`: 185/185 PASS (debug i release).
- Read-only probe na hostu (dočasný bin, pak smazán): `scan_observed` vidí
  `wlan5` 192.168.88.0/24, gw 192.168.88.1, driver `rtl8xxxu`; `iwd::stations`
  vrátí `wlan5 = Some("DomaciWiFi")`, `wlan6 = None`; `NetlinkWatcher::new()`
  OK. IWD D-Bus běží jako user souběžně s `iwd-applet --genmon`, bez konfliktu.
- RSS: **6 528 kB debug**, **3 228 kB release**; binárka **1,2 MB** (zbus +
  tokio; stále hluboko pod cílem 10 MB). Release build ~75 s.
- Na hostu nic aplikováno, sudo nepoužito, git jen lokálně.

## 2026-12-28 — fáze 4: GUI, tray, notifikace, režimy a změna čísel wlan

### Detekce podle SSID/brány (dotaz uživatele na prohození wlan čísel)
- Uživatel upozornil, že po restartu se mohou prohodit `wlan5`/`wlan6` a
  dosavadní párování podle `*_iface` by pak linku nenašlo / přiřadilo špatně.
- `spojka-core::detect.rs`: nové `match_score()` — `*_iface` je jen preference
  (skóre 0), jiné rozhraní se přijme při shodě `*_ssid` nebo statické
  `*_gateway` (skóre 1); pokud `*_iface` sedí, ale nesedí gateway, je to
  slabší kandidát (skóre 2), takže vyhraje jiné rozhraní se správnou gatewayí.
  Rozhraní s jiným SSID (když iwd hlásí SSID) se odmítne i při shodě jména.
  Bez iwd se důvěřuje nakonfigurovanému rozhraní.
- 4 nové unit testy: SSID se přesunulo na jiný `wlanX`, staré rozhraní má
  jiné SSID, dva adaptéry na stejném SSID (preference `*_iface`), statická
  gateway po prohození čísel. Netns test přidán se statickým configem
  `wifi_iface = wlan99` + `wifi_gateway = 10.10.1.1`: démon najde `wlan5`,
  tabulka 101 routuje přes `wlan5`.
- Poznámka: v doporučeném configu je `wifi_ssid` základní identita; bez SSID
  (statický režim) stačí správná gateway. Po změně čísla za běhu nová linka
  čeká na 5 health checků (~15 s).

### Implementace
- `spojka-core`:
  - `Cargo.toml`: přidáno `serde` + `serde_json` (přes `cargo add`) pro sdílené
    IPC typy.
  - `ipc.rs`: `Mode {Both,Backup,Wifi,Mobile}`, `LeaveTarget`, `Command`
    (pevné řetězce `status`, `on`, `off`, `mode …`, `leave …`), `LinkStatus`
    s `latency_ms`, `Status` s `mode`/`leave`, `Reply`, synchronní klient
    `request()` s 2s timeouty a `socket_path()` s `SPOJKA_SOCKET`. Testy.
  - `events.rs`: čistý `NoticeTracker` + `Notice` (mobil připojen, failover,
    ztráta linky, obě dole, stejná veřejná IP), české texty, akce „Spojit“
    pro mobil, `effective_links()` podle režimu, `same_public_ip()` ignorující
    prázdné výstupy. 5 testů.
- `spojkad`:
  - `Mode` stav (default `both`); `on` aktivuje `both`; `mode` přepne/zapne;
    `Backup` = wifi když zdravá jinak mobil, `Wifi`/`Mobile` omezí aktivní
    sadu; reconcile ukončí spojení vyřazené změnou režimu.
  - `leave wifi|mobile`: nejdřív `cleanup_network`, pak dočasná default route
    `via gw dev iface metric 5` (`LEAVE_METRIC`) a záznam
    `/run/spojka/leave`; tick při vypnutí routu sleduje změnu iface/gw a při
    zmizení linky ji smaže a vrátí systémové routování. `leave system` jen
    uklidí. `apply.rs` má `add_leave_route`/`remove_leave_route`;
    `cleanup_network` leave routu maže; `scripts/rescue.sh` přidán úklid
    metric 5.
  - Health probe vrací latenci (min z úspěšných cílů), `uncached` do
    `latency_ms`; `status` se serializuje ze sdíleného `Status` (místo
    ručního `json!`).
- `crates/spojka` (nový, binary `spojka`):
  - Slint 1.19.1 jen s potřebnými features (`std`, `backend-winit-x11`,
    `renderer-software`, `compat-1-2`), build-dep `slint-build`; `build.rs`
    kompiluje `ui/main.slint`.
  - `ui/main.slint`: okno 380×560, tmavý/světlý motiv, karty Wi-Fi/Mobil,
    celková rychlost, `Path` graf 60 s, přepínač režimu, velké Spojit/Odpojit
    a dialog „Na čem chceš zůstat?“ (Domácí Wi-Fi / Mobilní data / Nechat na
    systému). Systémové písmo (bez vlastního fontu), zaoblené karty, jedna
    akcentní barva.
  - `src/main.rs`: CLI `status|on|off|mode|leave` (+ `--help`, `--show`);
    bez argumentu GUI. Poller v samostatném vlákně čte socket 1×/s, rychlosti
    a spotřebu z `/proc/net/dev` (reset při změně rozhraní), drží 60 vzorků
    historie, GUI aktualizuje přes `upgrade_in_event_loop`; po zavření okna
    proces skončí. Motiv: `SPOJKA_THEME`, `GTK_THEME`, pak
    `xfconf-query -c xsettings -p /Net/ThemeName`. 3 unit testy.
- `crates/spojka-tray` (nový, binary `spojka-tray`):
  - `ksni 0.4.0` (StatusNotifierItem) + `notify-rust 4.19.1` s
    `default-features=false, features=["d"]` — místo výchozího `zbus` používá
    libnotify přes systémový `libdbus`, aby se v buildu nepotkaly dvě verze
    zbusu (ksni má zbus 6, default notify-rust zbus 5). Na hostu je
    `dbus-1` 1.16.6.
  - Ikona 22×22 ARGB (síťové pořadí `[A,R,G,B]`) kruh: zelená (obě linky),
    oranžová (jedna), červená (žádná), šedá (vypnuto / démon neběží).
  - Menu: stav (neaktivní), Otevřít Spojku, Spojit/Odpojit, Režim
    (checkmark), Odpojit a nechat na systému (enabled jen když běží), oddělovač,
    Ukončit tray. Klik na ikonu spustí `spojka --show` (vedle sebe).
  - Poll 1×/s (spawn_blocking), notifikace z `NoticeTracker`; notifikace
    mobilu má akci „Spojit“ (`on`) a čeká na akci ve vlákně; selhání loguje
    hint na `xfce4-notifyd`.
  - Kontrola veřejné IP každých 30 s jen když jsou obě linky aktivní v `both`
    a oba ifacy existují v `/sys/class/net`: `curl -4 -s --max-time 8
    --interface <iface> https://ifconfig.me`; stejná neprázdná IP → jednou
    notifikace pro danou dvojici (reset při změně).
- `tests/netns.sh`: nové kontroly režimů (`backup` včetně failoveru na mobil
  a návratu, `wifi`, `mobile`, `both`), `leave wifi`/`mobile` (úklid, route
  metric 5, `ip route get`, změna na druhou linku, zmizení vybrané linky →
  route i `/run/spojka/leave` zmizí a návrat linky routu nevrátí, `leave
  system`, `on` po leave), statický config se změněným číslem rozhraní.
  **317/317 PASS** (debug i release).
- Docs: README, ARCHITECTURE, DEVELOPMENT, TROUBLESHOOTING,
  examples/spojka.conf.

### Chyby a objevy
1. **Slint typ `font-size`:** `in property <int> font-size: 14px` neprošlo
   (`Cannot convert length to int`); správně `in property <length>`.
2. **Slint generovaný setter:** `ui.set_mode(...)` očekává `SharedString`, ne
   `String` → doplněno `.into()`.
3. **`cargo check` spojka-tray:** `icon_accessible_desc` není metoda traitu
   `ksni::Tray` (odstraněna), stejně tak nepoužitý import `LinkKind` a lokální
   kopie `socket` v `menu()`; callbacky menu odpovídají ksni 0.4
   (`Box<dyn Fn(&mut Self, Option<String>)>`).
4. **Více zbusů v locku:** `ksni 0.4` potřebuje zbus 6, `i-slint-backend-winit`
   táhne zbus 5 (single-instance). Aby `notify-rust` nepřidal další větev,
   používá se `default-features=false, features=["d"]` → libnotify přes
   systémový `libdbus` 1.16.6 (`dbus` crate), ne zbus. V `Cargo.lock` tedy
   zůstávají zbus 5 (Slint) a zbus 6 (ksni), ale notify-rust je na zbusu
   nezávislý.
5. **Past s vnořeným heredoc se zopakovala** při hromadné úpravě docs přes
   `python3 - <<'PY'`: uvnitř řetězce byl řádek `PY` (ukázka falešného
   daemonu v DEVELOPMENT.md), takže bash heredoc ukončil dřív a zbytek řádků
   pustil jako příkazy shellu. Tentokrát šlo jen o read-only `ip rule`/`ip
   route show`/`curl` a chyby „soubor nenalezen“; žádná změna sítě ani souborů
   (Python skript spadl na SyntaxError před zápisem). Ponaučení: skripty pro
   editaci psát přes write tool do `/tmp/opencode/*.py`, ne heredoc v shellu.
6. **Host prostředí (read-only):** `xfce4-notifyd` běží, `notify-send` funguje;
   v session D-Busu je `org.kde.StatusNotifierWatcher` (panel systray plugin);
   `curl --interface wlan5 https://ifconfig.me` jako uživatel vrátil veřejnou
   IP; `xfconf-query` je k dispozici. `xvfb`/`xdotool`/`xwd`/`import` nejsou,
   takže screenshot GUI nejde udělat (vizuální kontrola na uživateli).
7. **Release build:** `cargo build --release -p spojka -p spojka-tray -p spojkad`
   trval 5 min 19 s (Slint + LTO; samotný démon byl dřív ~75 s). Velikosti:
   `spojka` 8,4 MB, `spojka-tray` 1,6 MB, `spojkad` 1,2 MB.
8. **RSS (release, změřeno):** démon **3 236 kB** (6 544 kB debug v netns),
   tray **4 144 kB**, GUI **18 480 kB** (cíl < 10 MB / < 10 MB / < 40 MB).
   GUI i tray se proti falešnému socketu na hostu (`DISPLAY=:0.0`,
   `SPOJKA_SOCKET`) spustily bez chyby a tray se zaregistroval do systray bez
   chybového logu; notifikace se v tomto testu nevyvolávala (na hostu funguje
   `notify-send`, `xfce4-notifyd` běží), vizuální kontrola GUI je na uživateli.

### Ověřeno
- `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --all` — zelené (spojka-core 31, nft syntax 2, spojkad 4,
  spojka 3; celkem 40 testů).
- `./tests/netns.sh`: 317/317 PASS (debug i release binárka).
- CLI `spojka status/on/off/mode/leave` proti falešnému socketu ověřeno.
- `bash -n scripts/rescue.sh` OK.
- Na hostu nic aplikováno, sudo nepoužito, git jen lokálně.

## 2026-12-28 — fáze 5: PKGBUILD, systemd služba, .desktop, dokumentace

- Přidán `PKGBUILD` (v kořeni repa, `pkgver=0.1.0`, `pkgrel=1`,
  `arch=x86_64`, `license=MIT`, `backup=('etc/spojka/spojka.conf')`,
  `install='spojka.install'`), `spojka.install`, `packaging/spojka.conf`,
  `packaging/spojkad.service`, `packaging/spojka.desktop`,
  `packaging/spojka-tray.desktop`.
- `source=()` je prázdné, `build()`/`package()` pracují nad `$startdir`
  (aktuální pracovní strom). Ověřeno drobným testem v `/tmp/opencode/pkgtest`,
  že `makepkg -f --nodeps` s prázdným `source=()` funguje; alternativa
  `source=("spojka::git+file://$startdir")` by vyžadovala commit a klonování.
  Pro veřejný build lze přepnout na `git+https://…` a `"$srcdir/$pkgname"`.
- Runtime `depends` odvozeny z `ldd` release binárek: `glibc`, `gcc-libs`,
  `fontconfig`, `freetype2`, `libpng`, `brotli`, `bzip2`, `expat`, `zlib`,
  `dbus` (notify-rust přes libdbus), `systemd-libs` (tray), `systemd`,
  `iproute2`, `nftables`, `bash`, `iwd`. `makedepends=('cargo')` (rustup
  poskytuje `cargo` i `rust`). `optdepends`: `curl`, `xfce4-notifyd`,
  `xfce4-panel`, `xfce4-genmon-plugin`.
- `spojkad.service`: `Type=simple`, `ExecStart=/usr/bin/spojkad --config
  /etc/spojka/spojka.conf`, `ExecStopPost=/usr/bin/spojkad --cleanup`,
  `Restart=on-failure`, `RestartSec=2`, `RuntimeDirectory=spojka`,
  `RuntimeDirectoryMode=2775`, `Group=spojka`, `CapabilityBoundingSet` +
  `AmbientCapabilities` jen `CAP_NET_ADMIN CAP_NET_RAW`,
  `NoNewPrivileges=true`, `After=network.target iwd.service
  systemd-networkd.service`, `WantedBy=multi-user.target`. Žádné
  `ProtectSystem=`/`ProtectKernelTunables=` (zápis do `/proc/sys` kvůli
  `rp_filter`/`src_valid_mark`).
- `RuntimeDirectory` vytvoří `/run/spojka` jako `root:spojka` 2775 (setgid),
  socket 0660 zdědí skupinu `spojka`. `prepare_run_dir` dělá `chmod 2775`
  (jako owner root projde) a `chown(0, gid spojka)` (bez `CAP_CHOWN` tiše
  selže, ale systémový adresář už má správného ownera). Skupinu `spojka`
  zakládá `spojka.install` (`post_install`/`post_upgrade`), `pre_remove`
  službu zastaví a zavolá `spojkad --cleanup`; službu instalační skript
  záměrně nezapíná, dokud uživatel neupraví config. Skupinu ani config
  nemaže.
- Tray autostart je `/etc/xdg/autostart/spojka-tray.desktop`
  (`OnlyShowIn=XFCE;`), ne user systemd unit — nevznikají duplicitní ikony.
  Launcher `spojka.desktop` má `Exec=spojka --show`.
- Šablona `packaging/spojka.conf` obsahuje jen komentáře, `wifi_iface`,
  `wifi_ssid = MojeDomaciWiFi` (placeholder, bez shody SSID démon nic
  neaplikuje), `wifi_weight`, `mobile_weight` a `reject_ipv6`; žádné skutečné
  SSID se do balíčku nedostane. Prázdný config je také validní.
- `spojka.install` a `PKGBUILD` jsou bez CRLF, `.gitignore` doplněn o `/pkg`,
  `/src`, `*.pkg.tar.zst`.
- Vše nainstalované soubory jsou v balíčku ověřené přes `bsdtar -t` a
  `.PKGINFO`; `pacman -U` ani `systemctl enable --now spojkad` nebyly na
  hostu spuštěné (root akce na uživateli). `spojka-tray`/`spojka` se při
  instalaci nespouští.

### Chyby a objevy
1. **`makepkg`: `install nemá být pole` (rc 12):** v PKGBUILD je `install=`
   skalární atribut (`install='spojka.install'`), ne pole jako `backup`.
2. **`mobile_weight` samotné dřív neprošlo:** parser v `config.rs` vyžadoval
   `mobile_iface` nebo `mobile_ssid`; šablona by bez hotspot SSID nešla
   naparsovat. Doplněno: blok `mobile_*` smí být jen `mobile_weight` (zapne
   auto-detekci USB tetheringu / iPhone subnetu), `wifi_*` nadále vyžaduje
   `wifi_iface` nebo `wifi_ssid`. Doplněn unit test
   `driver_only_mobile_block_and_example_config_parse` (parsuje i
   `packaging/spojka.conf`) a upraven `examples/spojka.conf`.
3. **`gdb-add-index: No debugging symbols` při balení:** release profil má
   `strip=true` a bez debuginfo; makepkg se zbytečně pokoušel indexovat
   symboly. Vyřešeno `options=('!strip' '!debug')` (cargo release už strippuje).
   Po prvním buildu před přidáním `!debug` zůstal starý
   `spojka-debug-0.1.0-1-x86_64.pkg.tar.zst` (12 kB) v kořeni repa; smazán a
   nový build už debug balíček nevytváří (glob `spojka-*.pkg.tar.zst` proto
   může matchnout víc souborů — používat přesný název).
4. **`desktop-file-validate`:** `Categories=Network;System;` hlásilo hint
   „více hlavních kategorií“; zůstalo jen `Categories=Network;`.
5. **`systemd-analyze verify packaging/spojkad.service`:** před instalací
   jen očekávaná hláška `Command /usr/bin/spojkad is not executable:
   Adresář nebo soubor neexistuje` (binárka ještě není v `/usr/bin`); syntaxe
   unitu je jinak v pořádku.
6. **`RuntimeDirectoryPreserve=yes` zbytečné:** systemd uklízí
   `RuntimeDirectory` až po `ExecStopPost` (default `no`), takže
   `spojkad --cleanup` ještě stihne přečíst `/run/spojka/sysctl/`; řádek
   odebrán, aby po pádu nezůstával prázdný adresář.

### Ověřeno
- `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --all` — zelené (spojka-core 32, nft syntax 2, spojkad 4,
  spojka 3; celkem 41 testů).
- `./tests/netns.sh`: 317/317 PASS (po úpravě parseru configu).
- `bash -n scripts/rescue.sh spojka.install PKGBUILD` OK;
  `desktop-file-validate` obou `.desktop` bez chyb.
- `makepkg -f` jako uživatel: `spojka-0.1.0-1-x86_64.pkg.tar.zst` vytvořen;
  `bsdtar -tf` ověřil všech 12 souborů (binárky, rescue, unit, 2× `.desktop`,
  `/etc/spojka/spojka.conf`, 4 soubory v `/usr/share/doc/spojka/`),
  `.PKGINFO` obsahuje `backup = etc/spojka/spojka.conf` a všechny `depends`.
- `sudo`/`pkexec` nepoužito, na hostu nic nainstalováno, síť nezměněna,
  git jen lokálně.

## 2026-12-28 — oprava vyvažování po prvním reálném testu (USB tethering + Wi-Fi)

- Uživatel připojil mobil přes USB tethering (`enp0s18f2u4`), GUI ukazovalo obě
  linky aktivní (Wi-Fi `wlan5` ping 316 ms, mobil ping 322 ms), ale `aria2c`
  (`-x 8 -s 8`, screenshot CN:4) stahoval jen přes mobil: Wi-Fi 79 kB celkem,
  mobil 35,3 MB.
- **Příčina podle `journalctl -u spojkad` a screenshotu:** Wi-Fi v tu dobu
  několikrát vypadla/vrátila se (19:35–19:40) a `aria2c` navázal spojení
  ještě předtím, než byla Spojka aktivní (nft tabulka ještě nebyla nasazená).
  Taková spojení mají `ct mark = 0`; output chain značku přiděluje jen
  `ct state new`, takže existující spojení zůstala navždy na systémové default
  routě `main` (tam vyhrál mobil). Druhý faktor: `numgen random mod 100` u malé
  dávky spojení (CN:4) mohl náhodou dát všechna spojení jedné lince (u 4
  spojení 6,25 %).
- **Oprava 1 — deterministické proložené vyvažování** (`spojka-core::rules`):
  `map marks` už nejsou dva souvislé intervaly, ale 100 slotů proložených
  Bresenhamovým zaokrouhlením (`weighted_sequence`); pravidlo je
  `numgen inc mod 100 map @marks` místo `numgen random`. Po sobě jdoucí nová
  spojení střídají linky: 30 → 15/15, 4 → 2/2, 8 → 4/4, 16 → 8/8 (u vah
  mimo 50/50 je každý prefix do jednoho spojení od ideálního podílu).
- **Oprava 2 — uklidit nemarkovaná spojení při aktivaci** (`spojkad`):
  `reconcile()` při přechodu z prázdného `nft_active` (žádná aktivní linka)
  do neprázdného zavolá `connections::kill_unmarked_connections()` — najde v
  `/proc/net/nf_conntrack` TCP záznamy s `mark=0` na veřejné cíle a ukončí je
  přes `ss -K` (lokální/privátní cíle a markované spoje nechá). Aplikace se
  připojí znovu a už dostanou mark. `parse_conntrack` teď defaultně čte
  chybějící `mark=` jako 0 a filtruje lokální cíle i pro markované spoje.
  Pozn.: spojení vytvořená v době, kdy byla zdravá jen jedna linka, mají její
  mark a zůstávají na ní (záměr „spojení drží linku“).
- Testy: `rules.rs` — nový test `weighted_sequence_alternates_even_for_small_batches`
  a úprava testů mapy (počty 70/30 slotů); `connections.rs` — test
  `unmarked_parser_matches_zero_mark_and_skips_local_destinations`;
  `tests/netns.sh` — přesné 15/15 pro 30 spojení, 2/2 pro 4 spojení,
  nemarkované spojení otevřené při `off` se po `on` ukončí (`hold_client.py`).
- Docs: README, ARCHITECTURE, DEVELOPMENT, TROUBLESHOOTING (nová položka
  „Stahování (aria2c) jde jen jednou linkou“), tento deník.

### Ověřeno
- `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --all` — zelené (spojka-core 33, nft syntax 2, spojkad 5,
  spojka 3; celkem 43 testů).
- `./tests/netns.sh`: **322/322 PASS** (debug i release binárka;
  `SPOJKA_BIN=target/release/spojkad`).
- Balíček `spojka-0.1.0-1-x86_64.pkg.tar.zst` přebuildován (`makepkg -f`) a
  nainstalován přes `SUDO_ASKPASS=/tmp/opencode/askpass.sh sudo -A pacman -U`
  (`pkexec` po přihlášení selhal na `Error creating textual authentication
  agent: /dev/tty`), služba restartována; `/etc/spojka/spojka.conf` zůstal
  nedotčený.
- Na hostu se v tuto chvíli testuje jen přes data (Wi-Fi `wlan5` na hotspotu
  `MobilniHotspot`, USB odpojené); skutečný test obou linek s USB tetheringem
  dělá uživatel ručně zítra.

## 2026-12-29 — Wi-Fi ip rule mazal systemd-networkd

- Uživatel připojil domácí Wi-Fi (`wlan7`, SSID `DomaciWiFi`) i USB tethering
  (`enp0s18f2u4`, rndis_host) a obě linky byly v `spojka status` `active`.
  Přesto `ip rule show` obsahovalo jen pravidla mobilu (1102, 2102) — chyběly
  Wi-Fi pravidla 1101 a 2101. Nft mapa přitom správně střídala `0x101`/`0x102`,
  takže spojení s markem `0x101` neměla `ip rule` do tabulky 101 a propadla
  do `main` (default přes mobil s metrikou 100). Proto všechna data šla mobilem
  a po odpojení mobilu se neukončilo žádné spojení s markem `0x102`.
- **Příčina:** `systemd-networkd` (Arch, výchozí `networkd.conf`) má
  `ManageForeignRoutingPolicyRules=yes` a při rekonfiguraci linky (DHCP,
  probuzení ze spánku — v `journalctl` suspend/resume 18:33:52 a DHCP na
  `wlan7` 18:33:56) smaže `ip rule` bez `proto kernel`, tedy i pravidla
  Spojky. Pravidla mobilu se přidala až později při detekci USB (18:34:59),
  proto zůstala. `ManageForeignRoutes=yes` může stejně smazat i routes
  v tabulkách 101/102 (proto je `ip route replace … proto boot` zranitelné).
- **Oprava:**
  1. `packaging/10-spojka-networkd.conf` → `/etc/systemd/networkd.conf.d/`
     (`ManageForeignRoutingPolicyRules=no`, `ManageForeignRoutes=no`).
  2. `apply::add_link_rules` je idempotentní — `EEXIST` (File exists) bere jako
     úspěch; `reconcile` v `installed` větvi re-assertuje pravidla všech
     přítomných linek (nejen nových).
  3. Netlink watcher poslouchá i `RTMGRP_IPV4_RULE`; smazání pravidla/route
     vyvolá reconcile, který pravidla i routes (`ip route replace`) obnoví.
- Test: `tests/netns.sh` — nový regresní blok smaže `ip rule priority 1101`
  a default route tabulky 101, čeká na obnovení a ověří, že pravidlo není
  duplicitní. Celkem **325/325 PASS**.
- Ověřeno na hostu: po restartu služby pravidla 1101/1102/2101/2102 existují,
  `nft` má plnou tabulku (pozn. `grep -v 0x00000` filtroval i řádky
  s `0x00000101`, ne jen mapu — při diagnostice pozor), 6 paralelních
  `curl https://api.ipify.org` dalo 3× domácí IP `203.0.113.10` (wlan7)
  a 3× mobilní `198.51.100.20` (enp0s18f2u4).

## 2026-12-29 — test reálných klientů (Steam, qBittorrent, aria2c) + falešné výpadky linky

- **Test splitování:** 200 nových TCP spojení (100 sériově + 100 paralelně)
  dalo přesně 100× mark 257 a 100× mark 258. Při skutečném stahování:
  - `aria2c` s uživatelským příkazem (`-i .download.list -x4 -s4 ...`):
    za 60 s RX Wi-Fi 52,3 MB + mobil 32,2 MB, obě linky vytížené.
  - qBittorrent 5.3.1 (torrent GTA VI, uTP/UDP): za 10 s RX 5,65 MB Wi-Fi
    + 2,69 MB mobil; ~3200 conntrack flow pro port 54153 rozděleno
    1613 (mark 257) / 1605 (mark 258). Torrent předtím stál jen proto, že byl
    v qBittorrentu pozastavený, ne kvůli spojce.
  - Steam (update Stumble Guys): 26 HTTPS spojení, 20 s markem 257 (Wi-Fi)
    a 6 s markem 258 (mobil), reálné RX ~1,0 MB/s Wi-Fi + ~0,35 MB/s mobil
    (odpovídalo ~11,7 Mbps hlášeným Steamem). `ss -tp` přitom ukazoval všechny
    sockety s mobilní lokální IP — source IP se vybírá z `main` tabulky při
    `connect()` a nft masquerade ji přepíše na skutečnou odchozí linku.
- **Objevený problém:** během stahování přes obě linky spojkad každých
  ~70–85 s hlásil `link mobile failed health checks` a zabil 7–113 spojení
  (Steam pak hlásil `chunk download failures` a pozastavil update). Průběžné
  měření TCP connect na 1.1.1.1:443/8.8.8.8:443 přes obě linky ukázalo
  občasné ~1,02–1,06 s latence (ztracený SYN → retransmise po 1 s), zatímco
  `probe_timeout` byl `interval.min(1000 ms)` = přesně 1 s. Tři po sobě jdoucí
  probe tak vypršely na zdravé lince.
- **Oprava:** `probe_timeout = interval.min(2500 ms)` (`crates/spojkad/src/main.rs`);
  `pkgrel=3` a README na `spojka-0.1.0-3`. Po přebuildování a restartu služby
  proběhl 60s `aria2c` test (RX 52,3 / 32,2 MB) bez jediného falešného
  výpadku v journalu.
- **Ověřeno:** `cargo test --all` (43 testů), `tests/netns.sh` 325/325 PASS,
  balíček `spojka-0.1.0-3` nainstalován, `spojkad.service` active.

## 2026-12-29 — qBittorrent: uTP obchází spojku přes SO_BINDTODEVICE, TCP-only pomohlo

- **Symptom:** uživatel viděl u qBittorrentu většinu dat přes Wi-Fi, i když
  conntrack marky flow na portu 54153 byly ~50/50 (257/258) a `nft` počítadla
  ukazovala čistý RX Wi-Fi ~259 MB vs mobil ~30 MB (~90/10). API/Steam TCP
  přitom obě linky využívaly.
- **Příčina:** libtorrent binduje UDP listen sockety na konkrétní rozhraní
  (`192.168.88.19%wlan7:54153`, `10.88.157.148%enp0s18f2u4:54153`), tj.
  `SO_BINDTODEVICE`. Ověřeno testem socketu s `SO_BINDTODEVICE` + `SO_MARK`:
  `ip route get 1.1.1.1 mark 0x102 oif wlan7` → fallback do `main` → wlan7.
  Mark tedy u takto svázaných socketů egress nepřepne (u obou kombinací
  mark/rozhraní projde jen přes svázané rozhraní). uTP provoz jde z těchto
  socketů, takže nft mark ho neřídí; rozhoduje volba rozhraní v libtorrentu.
- **Pozn.:** ruční zápis `Session\BTProtocol=1` do `qBittorrent.conf`
  nefunguje (QSettings čte enum jako název); přes GUI (Předvolby → Připojení →
  Protokol připojení k peerům = TCP) qBittorrent zapíše
  `Session\BTProtocol=TCP`. Po pouhém přepnutí v GUI zůstávají otevřené staré
  uTP spoje, chce to restart qBittorrentu.
- **Řešení:** qBittorrent přepnut na TCP-only (po restartu). Odchozí TCP
  sockety nejsou vázané na device, takže mark + masquerade fungují (reply dst
  v conntracku odpovídá lince podle marku: 35× 257 → Wi-Fi, 34× 258 → mobil).
- **Výsledek TCP-only (2× 60 s):** RX Wi-Fi 31,0 MB + mobil 12,3 MB (72/28),
  ~360 KB/s průměr; předtím uTP ~153 KB/s a ~81/19. Mobil má vyšší latenci
  (ping 67 ms avg vs 16 ms Wi-Fi), takže poměr není přesně 50/50.
- **Úklid:** pomocná nft tabulka `inet diagc` po měření smazána; qBittorrent
  nechán běžet s torrentem GTA VI.
