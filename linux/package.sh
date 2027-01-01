#!/usr/bin/env bash
# Package the three staged binaries and their notices for this Debian host.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

version="${1:-}"
if [[ $# != 1 || ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo 'usage: bash linux/package.sh X.Y.Z' >&2
  exit 2
fi
arch="$(dpkg --print-architecture)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkg="$work/pkg"
mkdir -p "$pkg/DEBIAN" "$pkg/usr/share/doc/foldover" "$work/debian"
bash linux/stage.sh "$pkg/usr"
install -m 0644 LICENSE "$pkg/usr/share/doc/foldover/copyright"
printf '\nBundled component licenses are in /usr/share/foldover/.\n' >> "$pkg/usr/share/doc/foldover/copyright"
install -Dm 0644 linux/foldoverd.service "$pkg/usr/lib/systemd/user/foldoverd.service"

# Resolve the actual ABI requirements of this build, including GTK and
# libadwaita. The SSH program and icon loader are not linked libraries.
cat > "$work/debian/control" <<EOF_CONTROL
Source: foldover
Section: utils
Priority: optional

Package: foldover
Architecture: $arch
Description: Folder sync with a preview of every change
EOF_CONTROL
libs="$(cd "$work" && dpkg-shlibdeps -O pkg/usr/bin/* | sed -n 's/^shlibs:Depends=//p')"
[[ -n "$libs" ]] || { echo 'Could not determine runtime dependencies' >&2; exit 1; }
cat > "$pkg/DEBIAN/control" <<EOF_CONTROL
Package: foldover
Version: $version
Architecture: $arch
Maintainer: Foldover contributors <L-K-M@users.noreply.github.com>
Section: utils
Priority: optional
Homepage: https://github.com/L-K-M/Foldover
Depends: $libs, openssh-client, adwaita-icon-theme, librsvg2-common
Recommends: gnome-keyring
Description: Folder sync with a preview of every change
 Sync folders on local disks, mounted shares and SFTP servers.
 Includes the GTK desktop app, command line and background agent.
EOF_CONTROL
dpkg-deb --root-owner-group --build "$pkg" "dist/foldover_${version}_${arch}.deb"
