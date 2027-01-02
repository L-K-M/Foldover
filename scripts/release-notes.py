#!/usr/bin/env python3
"""Print GitHub release notes: install steps plus the version's changelog.

The Linux downloads named on the command line are the files the release
attaches (release-assets.py lists them), so the notes cannot point at a
file the release does not carry.
"""

import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent

INSTALL = """\
## Install

Foldover is signed ad hoc, not notarized. macOS 27 on Apple silicon.

1. Download `Foldover-{version}.zip` below and unzip it.
2. Move `Foldover.app` to `/Applications`.
3. Allow it to open by removing the download quarantine:

   ```sh
   xattr -dr com.apple.quarantine /Applications/Foldover.app
   ```

4. Open Foldover and choose **Turn On** to start the background agent.
{linux}
Preview a new pair before its first sync. Replaced and removed files are kept
in each folder's `.foldover/archive` for 30 days.
"""

LINUX = """
### Linux (x86-64)

The Linux packages are a preview build; keep independent backups. Each
command installs the file named before it.

{downloads}

Then open Foldover and choose **Start agent**. The
[Linux guide](https://github.com/L-K-M/Foldover/blob/v{version}/linux/README.md#start-the-native-app)
covers the background agent and updates.
"""

# The system each download is for and the command that installs it, in the
# order the notes list them.
DOWNLOADS = (
    (".rpm", "**Fedora 45:**", "sudo dnf install"),
    (".deb", "**Debian 13 or Ubuntu 24.04:**", "sudo apt install"),
    (".flatpak", "**Flatpak, local folders only:**", "flatpak install --user"),
)

# A download is named in a code span and copied into a terminal, so its
# name may hold only characters that are safe in both.
NAME = re.compile(r"[A-Za-z0-9._+~-]+")


def changelog(version: str) -> str:
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    match = re.search(
        rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", text, re.M | re.S
    )
    return match.group(1).strip() if match else "See CHANGELOG.md."


def linux_section(version: str, downloads: list[str]) -> str:
    """The Linux install steps, or an empty string without Linux downloads."""
    if not downloads:
        return ""
    names = [pathlib.Path(download).name for download in downloads]
    for name in names:
        if not NAME.fullmatch(name):
            sys.exit(f"error: {name} has characters the notes cannot show")
        if not name.endswith(tuple(suffix for suffix, _, _ in DOWNLOADS)):
            sys.exit(f"error: {name} is not a Linux package or Flatpak")
    steps = [
        f"- {label} download `{name}` and run `{command} ./{name}`."
        for suffix, label, command in DOWNLOADS
        for name in names
        if name.endswith(suffix)
    ]
    return LINUX.format(version=version, downloads="\n".join(steps))


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit("usage: release-notes.py X.Y.Z[-suffix] [LINUX_DOWNLOAD...]")
    # Keep notes aligned with the version the publishing pipeline accepted.
    shape = subprocess.run(
        ["bash", str(ROOT / "scripts/version-shape.sh")],
        check=True, capture_output=True, text=True,
    ).stdout
    if not shape or not re.fullmatch(shape, sys.argv[1]):
        sys.exit("usage: release-notes.py X.Y.Z[-suffix] [LINUX_DOWNLOAD...]")
    version = sys.argv[1]
    print(INSTALL.format(
        version=version, linux=linux_section(version, sys.argv[2:]),
    ))
    print("## Changes\n")
    print(changelog(version))


if __name__ == "__main__":
    main()
