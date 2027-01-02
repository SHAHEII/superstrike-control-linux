#!/bin/sh
# Copy the built programs and their files into a package folder. Used by the Debian, Arch and Nix packages.
#   install-files.sh <root> [prefix=/usr] [folder with the programs=target/release, or - if they are there already]
set -eu
cd "$(dirname "$0")/.."
root=$1 prefix=${2-/usr} bin=${3-target/release}
d=$root$prefix
if [ "$bin" != - ]; then
  for p in superstrike-gui superstrike-hits superstrike-watch; do install -Dm755 "$bin/$p" "$d/bin/$p"; done
fi
for r in packaging/udev/*.rules; do install -Dm644 "$r" "$d/lib/udev/rules.d/$(basename "$r")"; done
for s in superstrike-watch superstrike-apply; do
  mkdir -p "$d/lib/systemd/user"
  sed "s|/usr/bin/|$prefix/bin/|" "packaging/systemd/$s.service" > "$d/lib/systemd/user/$s.service"
  chmod 644 "$d/lib/systemd/user/$s.service"
done
install -Dm644 packaging/superstrike-gui.desktop "$d/share/applications/superstrike-gui.desktop"
install -Dm644 packaging/superstrike-gui.svg "$d/share/icons/hicolor/scalable/apps/superstrike-gui.svg"
for f in README.md CHANGELOG.md docs/PROTOCOL.md LICENSE NOTICE; do
  install -Dm644 "$f" "$d/share/doc/superstrike-control/$(basename "$f")"
done
