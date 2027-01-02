#!/usr/bin/env bash
# Shared payload for native packages and the isolated Flatpak prefix.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
prefix="${1:?missing staging prefix}"
mkdir -p "$prefix/bin" "$prefix/share/foldover"
install -m 0755 dist/foldover{,d,-gtk} "$prefix/bin/"
install -m 0644 dist/Third-Party-Notices.txt dist/Rust-Licenses.html "$prefix/share/foldover/"
install -Dm 0644 linux/ch.lkmc.foldover.desktop "$prefix/share/applications/ch.lkmc.foldover.desktop"
install -Dm 0644 linux/ch.lkmc.foldover.metainfo.xml "$prefix/share/metainfo/ch.lkmc.foldover.metainfo.xml"
for size in 16 32 64 128 256 512; do
  install -Dm 0644 "apple/Foldover/Assets.xcassets/AppIcon.appiconset/icon-$size.png" \
    "$prefix/share/icons/hicolor/${size}x${size}/apps/ch.lkmc.foldover.png"
done
