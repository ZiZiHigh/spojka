# Maintainer: ZiZiHigh <ZiZiHigh@users.noreply.github.com>
# Local build from the current working tree (`makepkg -f` in the repo root).
# Once the project has a public git remote, switch source=() to
# source=("git+https://...") and build in "$srcdir/$pkgname".
pkgname=spojka
pkgver=0.1.0
pkgrel=3
pkgdesc="Bond home Wi-Fi and mobile data links per-connection (policy routing + nftables)"
arch=('x86_64')
license=('MIT')
depends=('glibc' 'gcc-libs' 'fontconfig' 'freetype2' 'libpng' 'brotli' 'bzip2'
         'expat' 'zlib' 'dbus' 'systemd-libs' 'systemd' 'iproute2' 'nftables'
         'bash' 'iwd')
makedepends=('cargo')
optdepends=('curl: compare public IPs in tray'
            'xfce4-notifyd: desktop notifications'
            'xfce4-panel: tray icon via StatusNotifierItem'
            'xfce4-genmon-plugin: panel module (future)')
backup=('etc/spojka/spojka.conf')
install='spojka.install'
# Cargo release profile already strips and emits no debuginfo.
options=('!strip' '!debug')

build() {
    cd "$startdir"
    cargo build --release --locked
}

package() {
    cd "$startdir"
    install -Dm755 target/release/spojkad "$pkgdir/usr/bin/spojkad"
    install -Dm755 target/release/spojka "$pkgdir/usr/bin/spojka"
    install -Dm755 target/release/spojka-tray "$pkgdir/usr/bin/spojka-tray"
    install -Dm755 scripts/rescue.sh "$pkgdir/usr/bin/spojka-rescue"
    install -Dm644 packaging/spojkad.service "$pkgdir/usr/lib/systemd/system/spojkad.service"
    install -Dm644 packaging/spojka.desktop "$pkgdir/usr/share/applications/spojka.desktop"
    install -Dm644 packaging/spojka-tray.desktop "$pkgdir/etc/xdg/autostart/spojka-tray.desktop"
    install -Dm644 packaging/spojka.conf "$pkgdir/etc/spojka/spojka.conf"
    install -Dm644 packaging/10-spojka-networkd.conf "$pkgdir/etc/systemd/networkd.conf.d/10-spojka.conf"
    install -Dm644 README.md "$pkgdir/usr/share/doc/spojka/README.md"
    install -Dm644 LICENSE "$pkgdir/usr/share/doc/spojka/LICENSE"
    install -Dm644 docs/ARCHITECTURE.md "$pkgdir/usr/share/doc/spojka/ARCHITECTURE.md"
    install -Dm644 docs/TROUBLESHOOTING.md "$pkgdir/usr/share/doc/spojka/TROUBLESHOOTING.md"
}
