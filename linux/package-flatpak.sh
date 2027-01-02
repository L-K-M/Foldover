#!/usr/bin/env bash
# Build on the oldest supported Debian/Ubuntu host. Fedora may link newer
# glibc symbols than the GNOME runtime provides.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ $# != 0 && $# != 3 ]]; then
  echo 'usage: bash linux/package-flatpak.sh [REPO HTTPS_URL SIGNING_FINGERPRINT]' >&2
  exit 2
fi

id=ch.lkmc.foldover
arch="$(flatpak --default-arch)"
runtime=https://dl.flathub.org/repo/flathub.flatpakrepo
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
repo="$work/repo"
sign=()
if [[ $# == 3 ]]; then
  if [[ ! $2 =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?(/[a-zA-Z0-9._/-]*)?$ || ! $3 =~ ^[[:xdigit:]]{40}$ ]]; then
    echo 'Supply a public HTTPS repository URL and a full OpenPGP fingerprint.' >&2
    exit 2
  fi
  repo="$1"
  sign=("--gpg-sign=$3")
  gpg --batch --export "$3" >"$work/key"
  test -s "$work/key"
fi

build="$work/build"
bash linux/stage.sh "$build/files"
install -m 0755 linux/flatpak-launch "$build/files/bin/foldover-launch"
install -m 0644 LICENSE "$build/files/share/foldover/LICENSE"
sed -i 's/^Exec=foldover-gtk$/Exec=foldover-launch/; s/SFTP;NAS;//' "$build/files/share/applications/$id.desktop"
sed -i 's/syncs folders between local disks, mounted shares and SFTP/syncs folders you choose with the file/; s/servers\. Compare/picker. Compare/; s/Sync on demand, on a schedule or when files change/Scheduled syncs run while Foldover is open/' "$build/files/share/metainfo/$id.metainfo.xml"
appstreamcli compose --no-net --prefix=/ --origin="$id" --components="$id" \
  --data-dir="$build/files/share/app-info/xmls" --icons-dir="$build/files/share/app-info/icons/flatpak" \
  "$build/files"
cat >"$build/metadata" <<META
[Application]
name=$id
runtime=org.gnome.Platform/$arch/50
sdk=org.gnome.Sdk/$arch/50
META
flatpak build-finish --command=foldover-launch --socket=wayland --socket=fallback-x11 \
  --share=ipc --device=dri "$build"
flatpak build-export "${sign[@]}" "$repo" "$build" stable
flatpak build-update-repo "${sign[@]}" "$repo"
if [[ $# == 3 ]]; then
  cat >"dist/$id.flatpakref" <<REF
[Flatpak Ref]
Name=$id
Branch=stable
Title=Foldover
Url=$2
RuntimeRepo=$runtime
GPGKey=$(base64 -w0 "$work/key")
REF
else
  # The version tells a download apart from the one beside it in a
  # Downloads folder, as it does for the packages.
  version="$(dist/foldoverd --version | cut -d' ' -f2)"
  flatpak build-bundle --runtime-repo="$runtime" "$repo" "dist/Foldover-$version-$arch.flatpak" "$id" stable
fi
