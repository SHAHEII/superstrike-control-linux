#!/bin/sh
# Build dist/superstrike-control_<version>_<arch>.deb. Run it on Debian / Ubuntu, or from any distro with:
#   docker run --rm -v "$PWD":/src -w /src rust:bookworm sh packaging/debian/build.sh
# Needs: cargo (1.95+), dpkg-dev, libfontconfig-dev
set -eu
cd "$(dirname "$0")/../.."
command -v dpkg-shlibdeps >/dev/null && dpkg -s libfontconfig-dev >/dev/null 2>&1 ||
  { apt-get update -q && apt-get install -qy --no-install-recommends dpkg-dev libfontconfig-dev; }
target=${CARGO_TARGET_DIR:-target}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
arch=$(dpkg --print-architecture)
cargo build --release --locked

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
sh packaging/install-files.sh "$root" /usr "$target/release"
doc=$root/usr/share/doc/superstrike-control
gzip -9n "$doc/CHANGELOG.md" "$doc/PROTOCOL.md"
cat NOTICE LICENSE > "$doc/copyright"
rm "$doc/NOTICE" "$doc/LICENSE"

# libraries the programs link to; the desktop ones below are only loaded while running
mkdir -p "$work/debian" "$root/DEBIAN"
printf 'Source: superstrike-control\n\nPackage: superstrike-control\nArchitecture: any\n' > "$work/debian/control"
linked=$(cd "$work" && dpkg-shlibdeps -O root/usr/bin/* 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
cat > "$root/DEBIAN/control" <<CONTROL
Package: superstrike-control
Version: $version
Architecture: $arch
Maintainer: SHAHEII <SHAHEII@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $linked, libfontconfig1, libwayland-client0, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcursor1, libxi6
Recommends: libnotify-bin
Section: utils
Priority: optional
Homepage: https://github.com/SHAHEII/superstrike-control-linux
Description: Settings for the Logitech G PRO X2/X3 SUPERSTRIKE mouse
 Change click feel (actuation, haptics, rapid trigger), DPI and polling rate up
 to 8000 Hz, and keep the settings after the mouse sleeps. With a window, a
 tray icon, a background service and a command line.
CONTROL
cat > "$root/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if [ "$1" = configure ] && command -v udevadm >/dev/null && [ -d /run/udev ]; then
  udevadm control --reload-rules || true
  udevadm trigger --subsystem-match=hidraw || true
fi
POSTINST
chmod 755 "$root/DEBIAN/postinst"
mkdir -p dist
dpkg-deb --build --root-owner-group -Zxz "$root" "dist/superstrike-control_${version}_$arch.deb"
