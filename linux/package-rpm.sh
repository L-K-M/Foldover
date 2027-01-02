#!/usr/bin/env bash
# Package the three staged binaries and their notices for this Fedora host.
# Same dist/ inputs and X.Y.Z contract as linux/package.sh. rpm's automatic
# dependency scanner resolves the linked libraries (GTK 4, libadwaita, ...);
# the spec declares only what the scanner cannot see.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

version="${1:-}"
if [[ $# != 1 || ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo 'usage: bash linux/package-rpm.sh X.Y.Z' >&2
  exit 2
fi

command -v rpmbuild >/dev/null 2>&1 ||
  { echo 'rpmbuild not found - install it with: sudo dnf install rpm-build' >&2; exit 2; }

arch="$(uname -m)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
top="$work/rpmbuild"
stage="$work/stage"
mkdir -p "$top"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS,tmp}
bash linux/stage.sh "$stage/usr"
install -Dm 0644 LICENSE "$stage/usr/share/licenses/foldover/LICENSE"
install -Dm 0644 linux/foldoverd.service "$stage/usr/lib/systemd/user/foldoverd.service"

cat > "$top/SPECS/foldover.spec" <<'EOF_SPEC'
Name:           foldover
Version:        %{pkg_version}
Release:        1%{?dist}
Summary:        Folder sync with a preview of every change
License:        Unlicense
URL:            https://github.com/L-K-M/Foldover
BuildArch:      %{pkg_arch}
BuildRequires:  systemd-rpm-macros
Recommends:     gnome-keyring

# The SSH client and icon loader are not linked libraries.
Requires:       openssh-clients
Requires:       adwaita-icon-theme
Requires:       librsvg2

%description
Foldover syncs folders on local disks, mounted shares and SFTP servers
and shows every change for review before it runs. Includes the GTK
desktop app, the command line and the background agent.

%install
cp -a '%{foldover_stage}/usr' '%{buildroot}/usr'

# The systemd file triggers reload user managers. Do not restart an
# ongoing sync or apply a preset that enables the agent on installation.
%preun
%systemd_user_preun foldoverd.service

%files
/usr/bin/foldover
/usr/bin/foldoverd
/usr/bin/foldover-gtk
/usr/share/foldover/Third-Party-Notices.txt
/usr/share/foldover/Rust-Licenses.html
/usr/share/licenses/foldover/LICENSE
/usr/share/applications/ch.lkmc.foldover.desktop
/usr/share/icons/hicolor/16x16/apps/ch.lkmc.foldover.png
/usr/share/icons/hicolor/32x32/apps/ch.lkmc.foldover.png
/usr/share/icons/hicolor/64x64/apps/ch.lkmc.foldover.png
/usr/share/icons/hicolor/128x128/apps/ch.lkmc.foldover.png
/usr/share/icons/hicolor/256x256/apps/ch.lkmc.foldover.png
/usr/share/icons/hicolor/512x512/apps/ch.lkmc.foldover.png
/usr/lib/systemd/user/foldoverd.service
/usr/share/metainfo/ch.lkmc.foldover.metainfo.xml
EOF_SPEC

# Preserve the exact binaries tested before packaging.
rpmbuild -bb \
  --define "_topdir $top" \
  --define "_tmppath $top/tmp" \
  --define "pkg_version $version" \
  --define "pkg_arch $arch" \
  --define "foldover_stage $stage" \
  --define '__brp_strip %{nil}' \
  --define 'debug_package %{nil}' \
  "$top/SPECS/foldover.spec"

built=( "$top/RPMS/$arch/foldover-$version-"*.rpm )
if [[ ${#built[@]} != 1 || ! -f "${built[0]}" ]]; then
  echo 'rpmbuild did not produce exactly one rpm' >&2
  exit 1
fi
out="dist/foldover-$version-1$(rpm --eval '%{?dist}').$arch.rpm"
mv "${built[0]}" "$out"
echo "-- wrote $out"
