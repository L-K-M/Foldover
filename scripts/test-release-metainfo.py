#!/usr/bin/env python3
"""Exercise the AppStream release hook with the versions the pipeline accepts."""

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ElementTree

ROOT = pathlib.Path(__file__).resolve().parent.parent

CHANGELOG = """\
# Changelog

## [Unreleased]

### Added

- Not released yet.

## [2.0.0] - 2026-12-25

### Added

- Linux **packages** for `Fedora` and
  [Debian](https://debian.org).
- A `second` item.

### Fixed

- A **fix** with <angle> & ampersand.

## [2.0.0-beta.1] - 2026-12-01

### Added

- A preview build.

## [1.9.0] - 2026-11-01

### Fixed

- Older fix.
"""

DETAILS = "https://github.com/L-K-M/Foldover/releases/tag/v{version}"


class ReleaseMetainfoTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = pathlib.Path(directory.name)
        (root / "scripts").mkdir()
        (root / "linux").mkdir()
        # The script finds its files relative to where it lives.
        for name in ("release-metainfo.py", "version-shape.sh"):
            shutil.copyfile(ROOT / "scripts" / name, root / "scripts" / name)
        shutil.copyfile(
            ROOT / "linux" / "ch.lkmc.foldover.metainfo.xml",
            root / "linux" / "ch.lkmc.foldover.metainfo.xml",
        )
        (root / "CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
        self.script = root / "scripts" / "release-metainfo.py"
        self.metainfo = root / "linux" / "ch.lkmc.foldover.metainfo.xml"

    def hook(self, version, *arguments):
        env = dict(os.environ, RELEASE_NEW_VERSION=version)
        return subprocess.run(
            [sys.executable, str(self.script), *arguments],
            capture_output=True, text=True, check=False, env=env,
        )

    def releases(self):
        """What a software center reads, newest first."""
        root = ElementTree.parse(self.metainfo).getroot()
        releases = []
        for release in root.iter("release"):
            description = release.find("description")
            releases.append(
                (
                    release.get("version"),
                    release.get("date"),
                    release.get("type"),
                    release.find("url").get("type"),
                    release.find("url").text,
                    [group.text for group in description.findall("p")] if description is not None else [],
                    [item.find("p").text for item in release.iter("li")],
                )
            )
        return releases

    def test_lists_the_release_with_its_date_and_entries(self):
        result = self.hook("2.0.0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.releases(),
            [
                (
                    "2.0.0",
                    "2026-12-25",
                    "stable",
                    "details",
                    DETAILS.format(version="2.0.0"),
                    ["Added", "Fixed"],
                    [
                        "Linux packages for Fedora and Debian.",
                        "A second item.",
                        "A fix with <angle> & ampersand.",
                    ],
                )
            ],
        )

    def test_the_newest_release_comes_first_and_a_rerun_adds_nothing(self):
        self.assertEqual(self.hook("1.9.0").returncode, 0)
        self.assertEqual(self.hook("2.0.0").returncode, 0)
        self.assertEqual([release[0] for release in self.releases()], ["2.0.0", "1.9.0"])
        listed = self.metainfo.read_text(encoding="utf-8")
        again = self.hook("2.0.0")
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertIn("lists release 2.0.0", again.stdout)
        self.assertEqual(self.metainfo.read_text(encoding="utf-8"), listed)

    def test_check_refuses_a_release_that_is_not_listed(self):
        before = self.metainfo.read_text(encoding="utf-8")
        refused = self.hook("2.0.0", "--check")
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn(
            "RELEASE_NEW_VERSION=2.0.0 scripts/release-metainfo.py", refused.stderr
        )
        self.assertEqual(self.metainfo.read_text(encoding="utf-8"), before)
        self.assertEqual(self.hook("2.0.0").returncode, 0)
        accepted = self.hook("2.0.0", "--check")
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.assertIn("lists release 2.0.0", accepted.stdout)

    def test_a_prerelease_is_a_development_release(self):
        self.assertEqual(self.hook("2.0.0-beta.1").returncode, 0)
        release, = self.releases()
        self.assertEqual(release[:4], ("2.0.0-beta.1", "2026-12-01", "development", "details"))
        self.assertEqual(release[5], ["Added"])
        self.assertEqual(release[6], ["A preview build."])

    def test_other_versions_are_refused(self):
        for version in ("2.0", "v2.0.0", " 2.0.0", "", "latest"):
            with self.subTest(version=version):
                result = self.hook(version)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("RELEASE_NEW_VERSION", result.stderr)

    def test_a_release_the_changelog_does_not_name_is_refused(self):
        result = self.hook("3.0.0")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CHANGELOG.md has no '[3.0.0] - YYYY-MM-DD' section", result.stderr)


if __name__ == "__main__":
    unittest.main()
