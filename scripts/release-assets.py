#!/usr/bin/env python3
"""List the Linux downloads a GitHub release attaches, refusing a wrong one.

ci.yml uploads the Linux packages it built and installed. Their file names
carry the version of that build, so matching each package against the
release's version keeps a stale or unversioned file off the release page.
Prints one absolute path per line.
"""

import pathlib
import sys

# The downloads the Linux jobs of ci.yml attach for one release, named as
# linux/package.sh, linux/package-flatpak.sh and linux/package-rpm.sh write
# them on the x86-64 hosts that build them. Exact: a package of another
# version, architecture or distribution is refused, not attached.
NAMES = (
    ("Debian package", "foldover_{version}_amd64.deb"),
    ("Flatpak bundle", "Foldover-{version}-x86_64.flatpak"),
    ("Fedora package", "foldover-{version}-1.fc45.x86_64.rpm"),
)


def downloads(version, directories):
    """Return the release's downloads, or raise ValueError naming each problem."""
    expected = {name.format(version=version): label for label, name in NAMES}
    files = []
    problems = []
    for directory in directories:
        try:
            entries = sorted(directory.iterdir())
        except OSError as error:
            problems.append(f"cannot read {directory}: {error.strerror}")
            continue
        for entry in entries:
            if entry.is_file():
                files.append(entry)
            else:
                problems.append(f"{entry} is not a file")
    found = {label: [] for label in expected.values()}
    for path in files:
        label = expected.get(path.name)
        if label is None:
            problems.append(
                f"{path} is not one of the {version} downloads: "
                + ", ".join(expected)
            )
        else:
            found[label].append(path)
    for label, paths in found.items():
        if not paths:
            problems.append(f"no {label} of version {version}")
        for path in paths[1:]:
            problems.append(f"two {label}s: {paths[0]} and {path}")
    if problems:
        raise ValueError("; ".join(problems))
    return [found[label][0].resolve() for label in expected.values()]


def main():
    arguments = sys.argv[1:]
    if len(arguments) < 2:
        print(
            "usage: release-assets.py X.Y.Z[-suffix] ARTIFACT_DIRECTORY...",
            file=sys.stderr,
        )
        return 2
    try:
        paths = downloads(arguments[0], [pathlib.Path(a) for a in arguments[1:]])
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    for path in paths:
        print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
