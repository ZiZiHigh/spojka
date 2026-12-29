# Řešení problémů

## Když spadne nebo rozbije síť

Vždy nejdřív uklidit:

```bash
sudo spojka-rescue        # z nainstalovaného balíčku (totéž co scripts/rescue.sh)
sudo ./scripts/rescue.sh  # z repa
```

Skript funguje bez internetu. Co dělá:
1. `systemctl stop spojkad` (pokud existuje)
2. `nft delete table inet spojka`
3. smaže `ip rule` priority 1101, 1102, 2101, 2102 (IPv4 i IPv6)
4. vyprázdní routovací tabulky 101 a 102
5. smaže dočasnou `leave` default routu s metrikou 5 podle
   `/run/spojka/leave` (a stejně ji maže `spojkad --cleanup`/`cleanup_network`)
6. vrátí sysctly uložené v `/run/spojka/sysctl/`
7. `rm -rf /run/spojka`
8. `systemctl restart iwd` a `systemctl restart systemd-networkd`

Po `rescue.sh` ověř, že je stav čistý:

```bash
ip rule
ip route show table 101; ip route show table 102
nft list ruleset
sysctl net.ipv4.conf.all.rp_filter net.ipv4.conf.all.src_valid_mark
systemctl status iwd systemd-networkd --no-pager
```

Očekáváno: `ip rule` jen `0: local`, `32766: main`, `32767: default`;
tabulky 101/102 neexistují; `nft list ruleset` bez tabulky `inet spojka`.

## Když rescue.sh nestačí

- Zkontroluj, že jsi root (`sudo -i`).
- Ručně smaž zbytky:
  ```bash
  nft delete table inet spojka
  ip rule del priority 1101; ip rule del priority 1102
  ip rule del priority 2101; ip rule del priority 2102
  ip route flush table 101; ip route flush table 102
  ```
- Znovu spusť `sudo systemctl restart iwd systemd-networkd`.
- Pokud nepomůže, restartuj počítač (změny Spojky jsou jen v runtime —
  nft pravidla, ip rule, ip route, sysctl; v `/etc` Spojka drží jen
  `/etc/spojka/spojka.conf`, který nic sám neaplikuje).

## Démon `spojkad` (fáze 2–4)

- Stav: `spojka status` (nebo JSON ze socketu: `enabled`, `applied`, `mode`,
  `leave`, `reject_ipv6`, linky včetně `state`, `latency_ms`).
- Režimy: `spojka mode both|backup|wifi|mobile` (při vypnutém démonu Spojku
  zapne; `backup` používá mobil jen když Wi-Fi není zdravá).
- Odpojení: `spojka leave wifi|mobile|system` — nejdřív uklidí všechny změny
  Spojky, pak volitelně přidá vybrané lince dočasnou default routu s metrikou
  5 (`ip route show default | grep metric`); `leave system` jen uklidí.
  Když vybraná linka zmizí, routa se sama odstraní. Pozor: ruční smazání
  `/run/spojka/leave` bez smazání routy nechá routu metric 5 viset — použij
  `leave system`/`rescue.sh`/`spojkad --cleanup`.
- Vypnutí bez úklidu: `off` jen odstraní pravidla (démon běží dál).
- Úklid po pádu: `sudo spojkad --cleanup` (nebo `sudo ./scripts/rescue.sh`,
  které navíc restartuje `iwd` a `systemd-networkd`).
- Testovací režim: `sudo spojkad --config … --test 60` — po 60 s samo uklidí.
- Když `spojkad` odmítne config: zkontroluj `examples/spojka.conf` (blok linky
  potřebuje `_iface` nebo `_ssid`; `_gateway`/`_subnet` vyžadují `_iface`,
  váhy 0–255, validní IPv4/CIDR, žádné neznámé/duplicitní klíče).
- Když auto-detekce linku nenajde: `status` ukáže `iface:null` / `state:
  "absent"`. Zkontroluj `ip -br addr` (rozhraní musí být UP a mít IPv4),
  `ip route` (pro auto gateway musí být default route dané linky v `main`),
  `iwctl station list` (SSID musí odpovídat `wifi_ssid`/`mobile_ssid`) a pro
  USB tethering `readlink /sys/class/net/<iface>/device/driver` (musí být
  `rndis_host`/`cdc_ncm`/`cdc_ether`/`ipheth`).
- Když je linka `failed` i když internet funguje: health check jde přes
  `SO_MARK` health mark a `ip rule` prioritu 2101/2102 do tabulky 101/102;
  ověř `ip rule`, `ip route show table 101|102` a že směrem k `1.1.1.1:443`
  nebo `8.8.8.8:443` nejde o firewall, který zahazuje. Po 3 neúspěších se
  linka vyřadí, po 5 úspěších vrátí (3 s interval → ~9 s / ~15 s).
- Když se po výpadku obou linek nevrátí nft tabulka: dokud je aspoň jedna
  linka přítomná, drží démon `ip rule` + routes + sysctl kvůli health
  checkům; nft se vytvoří, až je některá zdravá. Když zmizí i rozhraní, uklidí
  se vše a čeká se na nové. `status` má `"applied":false`, `"enabled":true`.
- Když `spojkad` loguje `iwd unavailable`: iwd nebo systemd D-Bus neběží /
  uživatel root nemá přístup k system busu; statické `*_iface` bez SSID
  funguje i bez iwd (jen se neověří SSID).
- **Po restartu se prohodila čísla `wlan5`/`wlan6` (nebo jiné `wlanX`) a linka
  se nenašla / je na špatném rozhraní:** `wifi_iface`/`mobile_iface` je jen
  preference. Pro spolehlivé párování nastav `wifi_ssid`/`mobile_ssid` (iwd
  musí být dostupné) nebo ve statickém režimu správnou `*_gateway`; Spojka pak
  linku najde podle SSID/brány na skutečném rozhraní. Když je `*_ssid` zadané
  a staré rozhraní je připojené k jinému SSID, odmítne se (nezmocní si ho).
  Zkontroluj `spojka status` (`iface`, `gateway`) a `iwctl station list`.
  Pokud je iwd nedostupné, SSID se neověří a použije se nakonfigurované
  rozhraní (může být po prohození špatné).
- **Změna čísla rozhraní se projeví až po chvíli:** netlink rescan je
  okamžitý, ale nová linka za běhu čeká na 5 zdravých health checků (~15 s).
- Když spojení hlásí `Network is unreachable` hned po startu: v hlavní
  routovací tabulce `main` chybí default route (output hook netfilteru běží až
  po prvním route lookupu). Na Arch to řeší `systemd-networkd`.
- **Stahování (aria2c) jde jen jednou linkou, i když GUI ukazuje obě aktivní:**
  Spojka vyvažuje **po spojeních**, ne po paketech — jedno TCP spojení drží
  svou linku. Nová spojení se při `both` střídají deterministicky (4 → 2+2,
  8 → 4+4, 16 → 8+8). Pokud jsou v GUI obě linky aktivní a přesto jde vše
  jednou linkou, zkontroluj:
  1. `spojka status` — obě linky musí být `active` (ne `failed`/`absent`) a
     `applied: true`; `sudo nft list table inet spojka` musí mít v mapě
     `type mark : mark` marky `0x101`/`0x102` a pravidlo `numgen inc mod 100`.
  2. Spojení otevřená **před** tím, než byla Spojka aktivní (před startem,
     po `off`, během výpadku obou linek), démon při přechodu do aktivního
     stavu ukončí (`kill_unmarked_connections`, hláška `killing … unmarked
     connection(s)` v `journalctl -u spojkad`); aplikace (aria2c s `-c` a
     `--max-tries=0`) se sama připojí a nová spojení už používají obě linky.
  3. Spojení vzniklá v době, kdy byla zdravá jen jedna linka (~15 s po
     připojení druhé, než projde 5 health checků), mají mark té jedné linky a
     zůstanou na ní. Počkej, až `spojka status` / GUI ukáže obě linky
     `aktivní`, a stahování spusť znovu (u aria2c stačí pauza/restart).
  4. U `aria2c` použij víc spojení: `aria2c -x 8 -s 8 -k 1M -c --max-tries=0
     --retry-wait=5 …` (nebo `-x16 -s16`). S `-x 8` je 4+4, s `-x 4` 2+2;
     jedno spojení vždy pojede jen jednou linkou.

- **Spojka běží, obě linky jsou aktivní, ale `ip rule show` nemá pravidla
  1101/2101 (Wi-Fi) a provoz jde jen mobilem (i přes správné marky v nft):**
  `systemd-networkd` má ve výchozím stavu `ManageForeignRoutingPolicyRules=yes`
  a `ManageForeignRoutes=yes` — při každé rekonfiguraci linky (DHCP lease,
  reconnect) smaže cizí `ip rule` a routes, včetně pravidel Spojky. Projeví se
  to typicky po probuzení ze spánku nebo připojení druhé linky.
  - Balíček instaluje `/etc/systemd/networkd.conf.d/10-spojka.conf` s oběma
    volbami `no` (plně se projeví po restartu `systemd-networkd`, tedy po
    rebootu; `systemctl restart systemd-networkd` lze i ručně).
  - `spojkad` se navíc sám léčí: `add_link_rules` je idempotentní (EEXIST =
    OK), pravidla všech přítomných linek se re-assertují při každém reconcile
    a netlink watcher od teď poslouchá i `RTMGRP_IPV4_RULE`, takže smazání
    cizím správcem vyvolá okamžitou opravu (i routes v tabulkách 101/102 přes
    `RTMGRP_IPV4_ROUTE`). Regresní test v `tests/netns.sh` pravidlo i route
    smaže a čeká na obnovení.
  - Rychlá kontrola: `ip rule show | grep -E '1101|1102|2101|2102'`,
    `ip route show table 101`, `ip route show table 102`,
    `systemctl restart spojkad` jako okamžitá záchrana.

## GUI, tray a notifikace (fáze 4)

- **GUI se neotevře / `cannot open window`:** GUI potřebuje X11 (`DISPLAY`) a
  běží jako uživatel (nikdy root). `spojka --show`; chyba `daemon not reachable`
  znamená, že neběží `spojkad` nebo uživatel není ve skupině `spojka` (práva
  socketu 0660; přidej se `sudo gpasswd -a "$USER" spojka` a znovu se
  přihlas, případně použij `SPOJKA_SOCKET` na testovací socket). Po zavření
  okna proces skončí.
- **Motiv je opačný / chci vynutit:** GUI čte `SPOJKA_THEME=light|dark`, pak
  `GTK_THEME`, pak XFCE `Net/ThemeName` přes `xfconf-query`; když se nic
  nenačte, použije tmavý motiv.
- **V tray není ikona:** `spojka-tray` potřebuje běžící `xfce4-panel` se
  systémovým tray pluginem (`xfce4-panel` → Pravé tlačítko → Panel →
  Add New Items → Status Tray Plugin). Ověř, že v session D-Busu je
  `org.kde.StatusNotifierWatcher`. Když tray nejde spustit, log říká
  `cannot register StatusNotifierItem`; ikona nemusí být vidět, když je panel
  v „autohide“ nebo je tray plugin vypnutý.
- **Nechodí notifikace:** nainstaluj/spusť `xfce4-notifyd` (na hostu běžel).
  Tray při selhání vypíše `notification failed: … (is xfce4-notifyd installed
  and running?)`. Notifikace o připojení mobilu má tlačítko „Spojit“ (pošle
  `on`); notifikace o výpadku/stejné IP jsou bez akce. Otestuj
  `notify-send 'Test' 'Ahoj'`.
- **Stejná veřejná IP se neupozorní:** kontrolu dělá jen tray, jen když jsou
  obě linky aktivní v `both`, každých 30 s, přes
  `curl -4 -s --max-time 8 --interface <iface> https://ifconfig.me`. Musí být
  nainstalovaný `curl` a obě rozhraní musí existovat v `/sys/class/net/`;
  pokud curl přes rozhraní selže (např. `SO_BINDTODEVICE` bez oprávnění),
  upozornění se nepošle. Jednou upozorní na danou dvojici IP; při změně IP se
  stav resetuje.
- **Klávesové zkratky / ovládání GUI:** GUI je myší; z terminálu jde vše
  ovládat přes `spojka on|off|mode …|leave …` (funguje i při zamrzlém GUI).
- **`spojka`/`spojka-tray` jako root:** nedělej to; potřebují uživatelský
  session D-Bus a X11. Root používá jen `spojkad`, `rescue.sh` a `--cleanup`.

## Instalace, služba a skupina (fáze 5)

- **Služba nejde spustit (`status=217/USER` nebo `Failed to determine group
  credentials`):** chybí skupina `spojka`. Zkontroluj
  `getent group spojka`; pokud není, založ ji (`sudo groupadd --system spojka`)
  a `sudo systemctl daemon-reload`, případně přeinstaluj balíček (spojka.install
  ji zakládá). Skupinu nemaž, dokud je služba nainstalovaná.
- **`spojka: daemon not reachable` / `Permission denied` na socketu:**
  zkontroluj `systemctl status spojkad.service` a
  `ls -l /run/spojka/spojka.sock` (musí být `srw-rw---- root spojka`).
  Uživatel musí být ve skupině `spojka` (`id -nG`); přidání přes `gpasswd`
  platí až po novém přihlášení (členství ve skupině procesu se mění jen
  novým loginem; `newgrp spojka` pomůže jen v daném shellu).
- **Démon hned po startu skončí (`cannot read /etc/spojka/spojka.conf` /
  `invalid config`):** `journalctl -u spojkad.service -n 50 --no-pager`.
  Ověř config (`spojka status` nejde, když démon neběží; zkus
  `sudo spojkad --config /etc/spojka/spojka.conf --test 5` po úpravě,
  nebo zkontroluj syntaxi podle `examples/spojka.conf`). Prázdný config je
  validní a démon jen čeká. Po úpravě configu `sudo systemctl restart spojkad`.
- **Služba se po restartu počítače nespustí:** instalační skript ji záměrně
  nezapíná; `sudo systemctl enable --now spojkad.service`.
- **Zastavení služby nenechalo `/run/spojka` / pravidla:** `systemctl stop
  spojkad.service` spustí `ExecStopPost=/usr/bin/spojkad --cleanup`, který
  smaže nft tabulku, ip rule, tabulky 101/102, `leave` routu, vrátí sysctly
  a smaže `/run/spojka`; když ani to nestačí, `sudo spojka-rescue`. Adresář
  `/run/spojka` je runtime (tmpfs), po restartu neexistuje.
- **Upgrade balíčku přepsal/nezměnil config:** `/etc/spojka/spojka.conf` je v
  `backup=()`; pacman při upgradu při změněné šabloně uloží novou verzi jako
  `/etc/spojka/spojka.conf.pacnew` a tvůj config nechá být. Slouč ručně.
- **Tray se po přihlášení nespustí:** autostart je
  `/etc/xdg/autostart/spojka-tray.desktop` s `OnlyShowIn=XFCE;`; v XFCE
  zkontroluj Nastavení → Session and Startup → Application Autostart → „Spojka
  tray“ a `xfce4-session` log. Ručně `spojka-tray`; ikona potřebuje
  Status Tray Plugin v panelu. Duplicitní ikony nevznikají, protože se
  nepoužívá user systemd unit.
- **Odinstalace:** `sudo systemctl disable --now spojkad.service` a
  `sudo pacman -R spojka`. `pre_remove` službu zastaví a zavolá
  `spojkad --cleanup`; `/etc/spojka/spojka.conf` (a případný `.pacnew`) a
  skupina `spojka` zůstávají — smaž je ručně, pokud je nechceš.
- **`systemd-analyze verify packaging/spojkad.service` varuje před
  instalací:** hláška `Command /usr/bin/spojkad is not executable` je
  očekávaná, dokud balíček není nainstalovaný.

## Známá omezení

- **Vyvažuje se po spojeních**, ne po paketech: jedno velké TCP spojení
  (např. jediný curl) pojede jen jednou linkou. Zrychlí jen více spojení
  (aria2c -x16, prohlížeč, torrenty…).
- **Bez globální IPv6**: wlan5 má jen `fe80::…`; odchozí veřejné IPv6 se při
  běhu Spojky odmítne (`reject`), aby aplikace použily IPv4.
- **Druhý adaptér / mobil**: `wlan6` (ath9k_htc) se použije jako mobilní
  linka, když je připojený na `mobile_ssid`; USB tethering a iPhone subnet se
  poznají podle ovladače/adresy. Notifikace „Spojit“ i porovnání veřejné IP
  řeší `spojka-tray` (fáze 4).
- **Suspend/resume**: démon nemá logind hook; po probuzení se stav srovná při
  nejbližším netlink eventu nebo do 3 s při health ticku.
- **`ss -K` fallback**: když nejde přečíst conntrack (např. rootless test),
  ukončí se všechna navázaná spojení na veřejné cíle, ne jen mrtvé linky.
- **`usbmuxd` chybí** — potřeba jen pro iPhone tethering (neřeší se).
- **Stejná veřejná IP obou linek**: pokud telefon sdílí domácí Wi-Fi, upozorní
  tray (jednou pro dvojici IP, kontrola každých 30 s, pouze v režimu `both`).
- **Tray a stejná IP**: závisí na `curl` a přístupu k veřejné službě
  `ifconfig.me`; bez internetu/curl se kontrola tiše přeskočí.
- **Režim `wifi`/`mobile` a výpadek zvolené linky**: když zvolená linka není
  zdravá, nft se smaže a provoz jde systémovou tabulkou `main` (stejné jako
  když není zdravá žádná linka), ne druhou linkou — to dělá jen `backup`.
- **Démon po `leave`**: dokud je démon běžící a `leave wifi|mobile`, routa
  metric 5 se drží a sleduje změny vybrané linky; po zmizení linky se vrátí
  systémové routování. `off`/`on`/`mode`/`leave` jsou runtime stav, po
  restartu démona se `leave` ztratí (a úklid `cleanup_network` routu smaže).

## Časté chyby

| Příznak | Příčina | Řešení |
|---|---|---|
| `nft` syntax error na vygenerovaném skriptu | starý nft (< 1.0.7) neumí `destroy table` | použít nft z Arch repa (1.1.7) |
| `unshare -rn` selže v testu | zakázané user namespaces | test se přeskočí; na Arch je povolený |
| `ip route replace default via …` hlásí `Nexthop has invalid gateway` | gateway není v dosahu žádné route na rozhraní | přidat subnet route do tabulky (generátor to dělá) |
| `ip rule` po pádu zůstaly | démon byl zabit bez cleanupu | `sudo ./scripts/rescue.sh` |
| Wi-Fi se po `rescue.sh` chvíli nepřipojí | restart `iwd` + `systemd-networkd` | počkat pár sekund, `iwctl station wlan5 show` |
