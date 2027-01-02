#!/usr/bin/env python3
"""Check which Linux downloads a release may attach."""

import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent

# What the Linux jobs of ci.yml upload for one release.
DEBIAN_JOB = ("foldover_1.2.3_amd64.deb", "Foldover-1.2.3-x86_64.flatpak")
FEDORA_JOB = ("foldover-1.2.3-1.fc45.x86_64.rpm",)
# The package each uploaded file holds, in the order release-assets.py lists them.
LABELS = ("Debian package", "Flatpak bundle", "Fedora package")


class ReleaseAssetsTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = pathlib.Path(directory.name)
        self.script = self.root / "release-assets.py"
        shutil.copyfile(ROOT / "scripts" / "release-assets.py", self.script)
        # One directory per downloaded artifact.
        self.debian_job = self.root / "linux-desktop"
        self.fedora_job = self.root / "linux-fedora"
        self.jobs = (self.debian_job, self.fedora_job)
        self.upload()

    def upload(self, *names):
        """Make `names` the downloaded files, replacing what was there."""
        for job in self.jobs:
            shutil.rmtree(job, ignore_errors=True)
            job.mkdir()
        for name in names:
            job = self.fedora_job if name.endswith(".rpm") else self.debian_job
            (job / name).write_bytes(b"package")

    def listing(self, version):
        return subprocess.run(
            [sys.executable, str(self.script), version, *map(str, self.jobs)],
            capture_output=True, text=True, check=False,
        )

    def refusal(self, version):
        """Return why the release refuses the current downloads."""
        result = self.listing(version)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertEqual(result.stdout, "")
        self.assertTrue(result.stderr.startswith("error:"), result.stderr)
        return result.stderr

    def test_a_complete_set_lists_one_download_per_package_in_order(self):
        self.upload(*DEBIAN_JOB, *FEDORA_JOB)
        result = self.listing("1.2.3")
        self.assertEqual(result.returncode, 0, result.stderr)
        listed = [pathlib.Path(line) for line in result.stdout.splitlines()]
        self.assertEqual(
            [path.name for path in listed],
            ["foldover_1.2.3_amd64.deb", "Foldover-1.2.3-x86_64.flatpak",
             "foldover-1.2.3-1.fc45.x86_64.rpm"],
        )
        self.assertEqual(listed[0].parent, self.debian_job.resolve())
        self.assertEqual(listed[2].parent, self.fedora_job.resolve())

    def test_a_missing_package_is_refused(self):
        complete = DEBIAN_JOB + FEDORA_JOB
        for missing, label in zip(complete, LABELS):
            with self.subTest(missing=missing):
                self.upload(*(name for name in complete if name != missing))
                self.assertIn(f"no {label} of version 1.2.3", self.refusal("1.2.3"))

    def test_a_download_of_another_version_is_refused(self):
        # The Flatpak bundle carried no version before it was named like the packages.
        for stale in ("Foldover-1.2.2-x86_64.flatpak", "Foldover-x86_64.flatpak",
                      "foldover_1.2.2_amd64.deb"):
            with self.subTest(stale=stale):
                self.upload("foldover_1.2.3_amd64.deb", stale,
                            "foldover-1.2.3-1.fc45.x86_64.rpm")
                self.assertIn(stale, self.refusal("1.2.3"))

    def test_two_packages_of_one_kind_are_refused(self):
        self.upload(*DEBIAN_JOB, *FEDORA_JOB, "foldover_1.2.3_arm64.deb")
        self.assertIn("foldover_1.2.3_arm64.deb", self.refusal("1.2.3"))

    def test_an_unexpected_file_is_refused(self):
        self.upload(*DEBIAN_JOB, *FEDORA_JOB, "smoke.log")
        self.assertIn("smoke.log", self.refusal("1.2.3"))

    def test_a_prerelease_matches_only_its_own_packages(self):
        beta = ("foldover_1.2.3-beta.1_amd64.deb",
                "Foldover-1.2.3-beta.1-x86_64.flatpak",
                "foldover-1.2.3-beta.1-1.fc45.x86_64.rpm")
        self.upload(*beta)
        self.assertEqual(self.listing("1.2.3-beta.1").returncode, 0)
        # The stable release of the same number cannot pick up the beta.
        self.assertIn(beta[0], self.refusal("1.2.3"))

    def test_a_missing_directory_is_refused(self):
        self.upload(*DEBIAN_JOB, *FEDORA_JOB)
        result = subprocess.run(
            [sys.executable, str(self.script), "1.2.3", *map(str, self.jobs),
             str(self.root / "not-downloaded")],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("not-downloaded", result.stderr)

    def test_argument_count(self):
        for arguments in ((), ("1.2.3",)):
            with self.subTest(arguments=arguments):
                result = subprocess.run(
                    [sys.executable, str(self.script), *arguments],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
