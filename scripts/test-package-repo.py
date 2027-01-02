#!/usr/bin/env python3
"""Stage a private APT repository twice and check what a disposable apt
client then sees. Runs on Debian or Ubuntu with apt-utils, dpkg-dev and
gnupg. Uses a throwaway signing key, a private GnuPG home and a private
apt state directory; nothing touches the user's keyring or package manager.
"""

import hashlib
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "linux" / "package-repo.sh"
URL = "https://packages.example.invalid/debian"
USER = "Foldover repository test <foldover@example.invalid>"


def run(*command, env=None, check=True):
    return subprocess.run(
        [str(part) for part in command], capture_output=True, text=True,
        check=check, env=env,
    )


def checksums(release):
    """The files the SHA256 stanza of a Release file lists: name -> (hash, size)."""
    stanza = re.search(r"^SHA256:\n((?: [^\n]+\n)+)", release, re.M).group(1)
    listed = {}
    for line in stanza.splitlines():
        digest, size, name = line.split()
        listed[name] = (digest, int(size))
    return listed


class PackageRepoTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = tempfile.TemporaryDirectory()
        cls.home = pathlib.Path(cls.root.name)
        # The script calls a plain `gpg`; the private home keeps its keys
        # and the signing key out of the user's keyring.
        cls.env = dict(os.environ, GNUPGHOME=str(cls.home / "signing"))
        pathlib.Path(cls.env["GNUPGHOME"]).mkdir(mode=0o700)
        run("gpg", "--batch", "--passphrase", "", "--quick-gen-key",
            USER, "ed25519", "sign", "86400", env=cls.env)
        listing = run("gpg", "--batch", "--with-colons", "--list-secret-keys",
                      env=cls.env).stdout
        cls.fingerprint = re.search(r"^fpr:{9}([0-9A-F]{40}):", listing, re.M).group(1)

    @classmethod
    def tearDownClass(cls):
        cls.root.cleanup()

    def setUp(self):
        self.work = pathlib.Path(tempfile.mkdtemp(dir=self.home))
        self.staging = self.work / "staging"
        self.packages = self.work / "packages"
        self.packages.mkdir()

    def package(self, version):
        """A tiny package with the name and version fields the script reads."""
        build = self.work / f"build-{version}"
        (build / "DEBIAN").mkdir(parents=True)
        (build / "DEBIAN/control").write_text(
            "Package: foldover\n"
            f"Version: {version}\n"
            "Architecture: all\n"
            "Maintainer: Foldover contributors <L-K-M@users.noreply.github.com>\n"
            "Section: utils\n"
            "Priority: optional\n"
            "Description: Folder sync with a preview of every change\n",
            encoding="utf-8",
        )
        path = self.packages / f"foldover_{version}_all.deb"
        run("dpkg-deb", "--root-owner-group", "--build", build, path)
        return path

    def stage(self, path):
        run("bash", SCRIPT, self.staging, URL, self.fingerprint, path, env=self.env)

    def apt(self, tool, *arguments):
        """Run an apt tool with only the staged source, its key and a private state."""
        client = self.work / "client"
        client.mkdir(exist_ok=True)
        (client / "lists").mkdir(exist_ok=True)
        source = client / "foldover.sources"
        # What the distributor hands out, pointed at the staged directory.
        source.write_text(
            (self.staging / "foldover.sources").read_text(encoding="utf-8")
            .replace(f"URIs: {URL}/", f"URIs: file://{self.staging}/")
            .replace("Signed-By: /usr/share/keyrings/foldover.asc",
                     f"Signed-By: {self.staging / 'foldover.asc'}"),
            encoding="utf-8",
        )
        return run(
            tool,
            "-o", f"Dir::State={client}",
            "-o", f"Dir::Etc::sourcelist={source}",
            "-o", "Dir::Etc::sourceparts=-",
            "-o", f"Dir::Cache={client}",
            "-o", "Debug::NoLocking=1",
            *arguments, check=False,
        )

    def test_a_rebuilt_repository_lists_only_its_package_lists(self):
        self.stage(self.package("0.0.1"))
        self.stage(self.package("0.0.2"))

        # The channel keeps both packages, and the index describes both.
        index = (self.staging / "Packages").read_text(encoding="utf-8")
        for version in ("0.0.1", "0.0.2"):
            self.assertIn(f"Filename: packages/foldover_{version}_all.deb", index)

        release = (self.staging / "Release").read_text(encoding="utf-8")
        # The previous Release was in the directory while this one was made.
        # It must not be listed: the file it described no longer exists.
        self.assertEqual(set(checksums(release)), {"Packages", "Packages.gz"})
        for name, (digest, size) in checksums(release).items():
            data = (self.staging / name).read_bytes()
            self.assertEqual(hashlib.sha256(data).hexdigest(), digest, name)
            self.assertEqual(len(data), size, name)
        self.assertEqual(re.search(r"^Origin: (.*)$", release, re.M).group(1), "Foldover")

        # Nothing but the repository is left for the distributor to upload.
        self.assertEqual(
            sorted(path.name for path in self.staging.iterdir()),
            ["InRelease", "Packages", "Packages.gz", "Release",
             "foldover.asc", "foldover.sources", "packages"],
        )

    def test_the_client_key_verifies_the_signed_release(self):
        self.stage(self.package("0.0.1"))
        client_keys = self.work / "client-keys"
        client_keys.mkdir(mode=0o700)
        # The client holds only the public key the distributor hands out.
        run("gpg", "--homedir", client_keys, "--batch", "--import",
            self.staging / "foldover.asc")
        verified = run("gpg", "--homedir", client_keys, "--verify",
                       self.staging / "InRelease", check=False)
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.assertIn("Good signature", verified.stderr)
        # What was signed is the Release file, byte for byte.
        signed = (self.staging / "InRelease").read_text(encoding="utf-8")
        body = signed.split("\n\n", 1)[1].split("-----BEGIN PGP SIGNATURE-----")[0]
        self.assertEqual(body, (self.staging / "Release").read_text(encoding="utf-8"))

    def test_a_disposable_client_updates_and_refuses_a_changed_index(self):
        self.stage(self.package("0.0.1"))
        self.stage(self.package("0.0.2"))

        updated = self.apt("apt-get", "update")
        self.assertEqual(updated.returncode, 0, updated.stderr)
        policy = self.apt("apt-cache", "policy", "foldover")
        self.assertEqual(policy.returncode, 0, policy.stderr)
        # The newest staged version is what the client would install.
        self.assertIn("Candidate: 0.0.2", policy.stdout)
        self.assertIn("0.0.1", policy.stdout)

        # A changed index is not the one the signature covers.
        with open(self.staging / "Packages.gz", "ab") as changed:
            changed.write(b"changed after signing")
        shutil.rmtree(self.work / "client")
        tampered = self.apt("apt-get", "update")
        self.assertNotEqual(tampered.returncode, 0, tampered.stdout)
        self.assertIn("Hash Sum mismatch", tampered.stderr)


if __name__ == "__main__":
    unittest.main()
