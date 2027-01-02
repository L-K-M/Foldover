#!/usr/bin/env python3
"""Check how the Flatpak build turns the staged desktop file and metainfo
into the sandboxed edition's, without needing Flatpak."""

import pathlib
import re
import shutil
import stat
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
ID = "ch.lkmc.foldover"
DESKTOP = f"share/applications/{ID}.desktop"
METAINFO = f"share/metainfo/{ID}.metainfo.xml"

# Each edit the script makes: file, text it must find once, its replacement,
# and a rewording of that text that the script must refuse.
EDITS = (
    (DESKTOP, "Exec=foldover-gtk", "Exec=foldover-launch",
     "Exec=/usr/bin/foldover-gtk"),
    (DESKTOP, "SFTP;NAS;", "", "SFTP;SSH;NAS;"),
    (METAINFO,
     "Foldover syncs folders between local disks, mounted shares and SFTP",
     "Foldover syncs folders you choose with the file",
     "Foldover syncs folders between disks, mounted shares and SFTP"),
    (METAINFO, "servers. Compare", "picker. Compare", "servers. Preview"),
    (METAINFO, "Sync on demand, on a schedule or when files change",
     "Scheduled syncs run while Foldover is open",
     "Sync on demand, on a schedule or as files change"),
)


def source(name):
    """The file as linux/stage.sh installs it into the package prefix."""
    return (ROOT / "linux" / pathlib.Path(name).name).read_text(encoding="utf-8")


class FlatpakEditionTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = pathlib.Path(directory.name)
        self.prefix = self.root / "files"
        self.script = self.root / "flatpak-edition.sh"
        shutil.copyfile(ROOT / "linux" / "flatpak-edition.sh", self.script)
        for name in (DESKTOP, METAINFO):
            (self.prefix / name).parent.mkdir(parents=True, exist_ok=True)
        self.install()

    def install(self, reword=None):
        """Stage the packaged files as linux/stage.sh does.

        `reword` is the text of one edit; that text is then reworded, as a
        change to linux/ would reword it.
        """
        for name in (DESKTOP, METAINFO):
            content = source(name)
            for file, text, _, reworded in EDITS:
                if file == name and text == reword:
                    content = content.replace(text, reworded)
            target = self.prefix / name
            target.write_text(content, encoding="utf-8")
            target.chmod(0o644)

    def stage(self, *arguments):
        return subprocess.run(
            ["bash", str(self.script), *map(str, arguments)],
            capture_output=True, text=True, check=False,
        )

    def read(self, name):
        return (self.prefix / name).read_text(encoding="utf-8")

    def test_the_staged_files_become_the_sandboxed_editions(self):
        result = self.stage(self.prefix)
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in (DESKTOP, METAINFO):
            expected = source(name)
            for file, text, replacement, _ in EDITS:
                if file == name:
                    self.assertEqual(expected.count(text), 1, text)
                    expected = expected.replace(text, replacement)
            self.assertEqual(self.read(name), expected, name)
        # The sandbox has no network and no agent once the window is closed,
        # so the listing must not promise either. Release notes may still
        # describe the native edition.
        description = re.search(r"<description>(.*?)</description>",
                                self.read(METAINFO), re.S).group(1)
        for name, text in ((DESKTOP, self.read(DESKTOP)), (METAINFO, description)):
            for claim in ("SFTP", "NAS", "mounted shares", "on a schedule",
                          "when files change"):
                self.assertNotIn(claim, text, f"{claim} in {name}")

    def test_a_reworded_source_fails_the_build_and_stays_as_it_was(self):
        for name, text, _, reworded in EDITS:
            with self.subTest(file=name, text=text):
                self.install(reword=text)
                path = self.prefix / name
                before = path.read_text(encoding="utf-8")
                self.assertIn(reworded, before)
                result = self.stage(self.prefix)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f"expected '{text}' exactly once", result.stderr)
                self.assertIn(str(path), result.stderr)
                # The edit that failed left its file alone, and no scratch file.
                self.assertEqual(path.read_text(encoding="utf-8"), before)
                self.assertEqual([entry.name for entry in path.parent.iterdir()],
                                 [path.name])

    def test_the_staged_files_keep_their_permissions(self):
        self.assertEqual(self.stage(self.prefix).returncode, 0)
        for name in (DESKTOP, METAINFO):
            self.assertEqual(stat.S_IMODE((self.prefix / name).stat().st_mode),
                             0o644, name)

    def test_argument_count(self):
        for arguments in ((), (self.prefix, "extra")):
            with self.subTest(arguments=arguments):
                result = self.stage(*arguments)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
