#!/usr/bin/env bash
# Describe the sandboxed Flatpak edition in the staged desktop file and
# metainfo: its launcher starts the sandbox's own agent, the sandbox has no
# network for SFTP and the agent exits with the window. Each edit must find
# its text exactly once, so a reworded source fails the build instead of
# letting the Flatpak advertise what its sandbox cannot do.
set -euo pipefail
if [[ $# != 1 ]]; then
  echo 'usage: bash linux/flatpak-edition.sh STAGED_PREFIX' >&2
  exit 2
fi
id=ch.lkmc.foldover
desktop="$1/share/applications/$id.desktop"
metainfo="$1/share/metainfo/$id.metainfo.xml"

rewrite() { # FILE TEXT REPLACEMENT [TEXT REPLACEMENT ...]
  # Every pair literally and once, or FILE stays as it was.
  local file="$1" work text
  shift
  work="$(mktemp "$file.XXXXXX")"
  cat "$file" >"$work"
  while (( $# )); do
    text="$1"
    if ! awk -v find="$1" -v put="$2" '
      {
        line = $0
        out = ""
        while ((i = index(line, find)) > 0) {
          out = out substr(line, 1, i - 1) put
          line = substr(line, i + length(find))
          count++
        }
        print out line
      }
      END { if (count != 1) exit 1 }' "$work" >"$work.edited"; then
      rm -f "$work" "$work.edited"
      echo "linux/flatpak-edition.sh: expected '$text' exactly once in $file." \
        "The source text changed; update this script." >&2
      return 1
    fi
    mv "$work.edited" "$work"
    shift 2
  done
  # Write through the staged file so its permissions survive.
  cat "$work" >"$file"
  rm -f "$work"
}

rewrite "$desktop" \
  'Exec=foldover-gtk' 'Exec=foldover-launch' \
  'SFTP;NAS;' ''
rewrite "$metainfo" \
  'Foldover syncs folders between local disks, mounted shares and SFTP' \
  'Foldover syncs folders you choose with the file' \
  'servers. Compare' 'picker. Compare' \
  'Sync on demand, on a schedule or when files change' \
  'Scheduled syncs run while Foldover is open'
