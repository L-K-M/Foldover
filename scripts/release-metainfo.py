#!/usr/bin/env python3
"""Add a released version to the Linux app's AppStream releases.

Post-bump hook for the release engine (RELEASE_POST_BUMP in
scripts/release.sh, after roll-changelog.py): GNOME Software and other
Linux software centers read `<releases>` to show which version they offer
and what it changed. The entry carries the version, the date the changelog
gives it and its entries as a list, and links to the GitHub release.

With --check it changes nothing and fails unless the release is listed:
the pre-tag hook (RELEASE_PRE_TAG), which also runs when a release tags
a version that was bumped by hand.

Usage: RELEASE_NEW_VERSION=X.Y.Z scripts/release-metainfo.py [--check]
"""

import os
import pathlib
import re
import subprocess
import sys
from xml.sax.saxutils import escape

ROOT = pathlib.Path(__file__).resolve().parent.parent
METAINFO = ROOT / "linux" / "ch.lkmc.foldover.metainfo.xml"
RELEASES = "  <releases>\n"
DETAILS = "https://github.com/L-K-M/Foldover/releases/tag/v{version}"
# Changelog groups, by their headings, in the words a software center shows.
GROUPS = {
    "added": "Added",
    "changed": "Changed",
    "deprecated": "Deprecated",
    "removed": "Removed",
    "fixed": "Fixed",
    "security": "Security",
}


def section(version: str) -> str:
    """The changelog's entries for `version`, without the heading."""
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    match = re.search(
        rf"^## \[{re.escape(version)}\] - (\d{{4}}-\d{{2}}-\d{{2}})[^\n]*\n(.*?)(?=^## \[|\Z)",
        text, re.M | re.S,
    )
    if not match:
        sys.exit(f"error: CHANGELOG.md has no '[{version}] - YYYY-MM-DD' section")
    return match.group(2)


def date_of(version: str) -> str:
    """The day the changelog gives `version`."""
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    match = re.search(rf"^## \[{re.escape(version)}\] - (\d{{4}}-\d{{2}}-\d{{2}})", text, re.M)
    if not match:
        sys.exit(f"error: CHANGELOG.md has no '[{version}] - YYYY-MM-DD' section")
    return match.group(1)


def entries(text: str) -> list[tuple[str, list[str]]]:
    """The section's bullets, by the group they sit under."""
    groups: list[tuple[str, list[str]]] = []
    title = ""
    for line in text.splitlines():
        heading = re.match(r"^### (.+)", line)
        if heading:
            name = heading.group(1).strip().lower()
            title = GROUPS.get(name, heading.group(1).strip())
        elif re.match(r"^- ", line):
            if not title:
                sys.exit("error: a changelog bullet sits under no '###' heading")
            if not groups or groups[-1][0] != title:
                groups.append((title, []))
            groups[-1][1].append(line[2:].strip())
        elif line.strip() and groups and groups[-1][1]:
            # A bullet that wraps onto its next lines.
            groups[-1][1][-1] += " " + line.strip()
    return groups


def plain(markdown: str) -> str:
    """AppStream lists carry text, not the changelog's Markdown."""
    text = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", markdown)
    return " ".join(text.replace("**", "").replace("`", "").split())


def release(version: str, kind: str, text: str) -> str:
    """The `<release>` element for a version and its changelog entries."""
    lines = [
        f'    <release version="{escape(version)}" date="{date_of(version)}" type="{kind}">',
        f'      <url type="details">{escape(DETAILS.format(version=version))}</url>',
    ]
    groups = entries(text)
    if groups:
        lines.append("      <description>")
        for title, bullets in groups:
            lines.append(f"        <p>{escape(plain(title))}</p>")
            lines.append("        <ul>")
            lines.extend(f"          <li><p>{escape(plain(bullet))}</p></li>" for bullet in bullets)
            lines.append("        </ul>")
        lines.append("      </description>")
    lines.append("    </release>")
    return "\n".join(lines)


def main() -> None:
    if sys.argv[1:] not in ([], ["--check"]):
        sys.exit("usage: RELEASE_NEW_VERSION=X.Y.Z release-metainfo.py [--check]")
    check_only = sys.argv[1:] == ["--check"]
    version = os.environ.get("RELEASE_NEW_VERSION", "")
    # Keep the entry aligned with the version the pipeline accepts.
    shape = subprocess.run(
        ["bash", str(ROOT / "scripts/version-shape.sh")],
        check=True, capture_output=True, text=True,
    ).stdout
    if not shape or not re.fullmatch(shape, version):
        sys.exit("error: RELEASE_NEW_VERSION must look like X.Y.Z or X.Y.Z-suffix")

    text = METAINFO.read_text(encoding="utf-8")
    # A rerun after a failed later step finds its release already listed.
    if re.search(rf'<release version="{re.escape(version)}"', text):
        print(f"-- {METAINFO.name} lists release {version}")
        return
    if check_only:
        sys.exit(
            f"error: {METAINFO.name} lists no release {version}; run "
            f"RELEASE_NEW_VERSION={version} scripts/release-metainfo.py and commit the result"
        )
    if text.count(RELEASES) != 1:
        sys.exit(f"error: {METAINFO.name} needs exactly one '<releases>' line to list releases under")

    changelog = section(version)
    kind = "development" if "-" in version else "stable"
    METAINFO.write_text(
        text.replace(RELEASES, RELEASES + release(version, kind, changelog) + "\n", 1),
        encoding="utf-8",
    )
    print(f"-- added release {version} to {METAINFO.name}")


if __name__ == "__main__":
    main()
