#!/usr/bin/env python3
"""List the Linux downloads a GitHub release attaches, refusing a wrong one.

ci.yml uploads the Linux packages it built and installed. Their file names
carry the version of that build, so matching each package against the
release's version keeps a stale or unversioned file off the release page.
Prints one absolute path per line.
"""

import fnmatch
import pathlib
import sys

# How linux/package.sh, linux/package-flatpak.sh and linux/package-rpm.sh
# name a package of the given version.
NAMES = (
    ("Debian package", "foldover_{version}_*.deb"),
    ("Flatpak bundle", "Foldover-{version}-*.flatpak"),
    ("Fedora package", "foldover-{version}-*.rpm"),
)


def downloads(version, directories):
    """Return the release's downloads, or raise ValueError naming each problem."""
    patterns = [
        (label, name.format(version=version)) for label, name in NAMES
    ]
    files = []
    problems = []
    for directory in directories:
        try:
            entries = sorted(directory.iterdir())
        except OSError as error:
            problems.append(f"cannot read {directory}: {error.strerror}")
            continue
        for entry in entries:
            if not entry.is_file():
                problems.append(f"{entry} is not a file")
            else:
                files.append(entry)
    found = {label: [] for label, _ in NAMES}
    for path in files:
        matched = False
        for label, pattern in patterns:
            if fnmatch.fnmatchcase(path.name, pattern):
                matched = True
                found[label].append(path)
        if not matched:
            problems.append(
                f"{path} is not a Foldover {version} package; expected "
                + " or ".join(pattern for _, pattern in patterns)
            )
    for label, _ in NAMES:
        if not found[label]:
            problems.append(f"no {label} of version {version}")
        for path in found[label][1:]:
            problems.append(f"two {label}s: {found[label][0]} and {path}")
    if problems:
        raise ValueError("; ".join(problems))
    return [found[label][0].resolve() for label, _ in NAMES]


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
