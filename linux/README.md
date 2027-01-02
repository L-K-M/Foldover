# Foldover for Linux

Foldover compares two folders and lets you review the changes before syncing.
Use local disks, already mounted shares or an SFTP server accessible with
your SSH keys. This is a preview build. Keep independent backups.

## Install on Fedora 45

Download the x86-64 RPM from [Releases](https://github.com/L-K-M/Foldover/releases).
In the directory containing the download, run the following command.

```sh
sudo dnf install ./foldover-*.fc45."$(uname -m)".rpm
```

## Install on Debian 13 or Ubuntu 24.04

Use the x86-64 package for your distribution, from
[Releases](https://github.com/L-K-M/Foldover/releases).

```sh
sudo apt install ./foldover_*.deb
```

## Start the native app

Open **Foldover** from the application menu. Choose **Start agent** to run it
for this login. The agent keeps working after the window closes. To start
it automatically at future logins, run `systemctl --user enable --now foldoverd.service`.
Use `systemctl --user disable --now foldoverd.service` to stop it and
turn off automatic startup. Stopping the agent interrupts running jobs.

Local packages add no software repository. To update, finish any
active jobs, close Foldover, install the newer package and run
`systemctl --user daemon-reload` followed by
`systemctl --user try-restart foldoverd.service`.
For a rebuild of the same version, use `dnf reinstall` or `apt install --reinstall`.
Stop the agent before removing Foldover with `sudo dnf remove foldover` or
`sudo apt remove foldover`.
Removal leaves your folders, archives and saved pairs in place.

## Install the Flatpak

Use the Flatpak for local folders. It has its own catalog and runs its
agent only while Foldover is open. Choose both folders with the file
picker to grant access. The sandbox has no network or general home
directory access. Use a native package for SFTP, paired devices or
unattended syncs. Avoid setting up the same folders in both editions.

Download the x86-64 bundle from [Releases](https://github.com/L-K-M/Foldover/releases).
In the directory containing the download, run the following commands.

```sh
flatpak install --user ./Foldover-*-"$(uname -m)".flatpak
flatpak run ch.lkmc.foldover
```

The bundle uses GNOME 50 from Flathub. Review the runtime source during
installation. A standalone bundle needs a new download to update.
[Signed repositories](distribution.md) let the software manager find
new versions. Automatic installation depends on your desktop settings.
This project does not yet host a Linux update repository.

## Sync your first pair

1. Choose **New pair** (Ctrl+N). Name the pair and select two existing
   folders. For SFTP, enter an address such as `sftp://user@host/~/Photos`.
   Use a trusted server and verify its SSH host key first. Server-side
   link changes can redirect access outside the selected folder.
   [SFTP limits](../docs/guide/nas-and-sftp.md) also apply on Linux.
2. Choose **Two-way sync**, **Backup** or **Mirror**. A backup keeps
   destination-only files. A mirror archives them. Leave the schedule
   on **Manual** for the first run. An automatic schedule can start
   immediately unless you require approval.
3. Save the pair and choose **Preview**. Check the directions, counts and
   any conflicts. Use the row menu to skip a file once, or **Resolve** to choose a
   version. **Keep both** saves a copy of B immediately after confirmation.
4. Choose **Sync now** and confirm. If the plan changes, Foldover asks for
   another review. Check the result and the history button for failures.
   The pair menu offers **Undo last sync** after a sync that copied or
   archived files. **Browse archive** lets you put individual items back.

Press Ctrl+R to refresh or Ctrl+W to close the window. The CLI uses the same
agent. See the [pair options](../README.md#pair-configuration) for
canaries, size and age limits, bandwidth limits and other advanced
settings. The editor preserves options it does not expose. Use the CLI to
edit non-UTF-8 folder paths and to restore a whole archive run.

## Pair a Linux computer or Mac

Use the native package with an unlocked Secret Service login keyring
(such as GNOME Keyring). Open **Devices** from the main menu or press
Ctrl+D. Start discovery on a trusted local network. Foldover announces
your computer’s name and device ID. It starts discovery again at login
if you have paired devices and the agent starts.

1. Choose **Allow pairing** on one computer. The window lasts ten minutes.
   On a Mac use the Mac-to-Mac controls.
2. Choose **Pair** on the other computer. Compare all six digits on both
   screens. Confirm on both only if the codes match.
3. On the computer offering a folder, choose **Share folder**. The other
   computer can read, change and delete files there. On the receiving
   computer choose **Browse folders** and select the folder for a new pair.
4. Choose **Stop sharing** or **Forget** to withdraw access.

If discovery is blocked, see `foldover --help` for pairing by address.
The agent uses multicast DNS and UDP. The native desktop build refuses
to pair when its credential store is unavailable.

## Build from source

Use rustup with the [pinned toolchain](../rust-toolchain.toml). Install
the development tools for your system.

On Fedora 45, run the following command.

```sh
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config python3 gtk4-devel libadwaita-devel libsecret-devel rpm-build systemd-rpm-macros
```

On Debian 13 or Ubuntu 24.04, run the following command.

```sh
sudo apt install build-essential pkg-config python3 libgtk-4-dev libadwaita-1-dev libsecret-1-dev dpkg-dev
```

From the repository root, run `scripts/build.sh app --install`.
To package without installing, run `scripts/build.sh app` followed by
`bash linux/package-rpm.sh "$(dist/foldoverd --version | cut -d' ' -f2)"`
on Fedora or `bash linux/package.sh "$(dist/foldoverd --version | cut -d' ' -f2)"`
on Debian or Ubuntu.
The package in `dist/` includes the desktop launcher, user service, CLI and
license notices. The installed notices are in `/usr/share/foldover/`.

Other distributions need GTK 4.10 or later, libadwaita 1.5 or later,
libsecret, their development files, a C toolchain, pkg-config and Python 3.
Run `scripts/build.sh app`, then start `dist/foldoverd` and
`dist/foldover-gtk` as the same unprivileged user in separate terminals.
The source build works without systemd when you run the agent yourself.
`scripts/build.sh core` still builds just the agent and CLI without GTK. The headless build uses session-only peer identities.

For the GTK smoke test, install `dbus-x11 xvfb xauth librsvg2-common adwaita-icon-theme`
or the Fedora equivalents and run `bash linux/smoke.sh` after building. It uses temporary folders
and an isolated agent. Unit tests run with
`cargo test --locked -p foldover-gtk --features desktop`.

In an isolated Linux test environment with GNOME Keyring and D-Bus, run
`python3 linux/peer-smoke.py` as an ordinary user. It creates two temporary
keyrings and checks pairing, restart and revocation.

## Scope and storage

- The agent stores data in `$XDG_DATA_HOME/foldover` (normally
  `~/.local/share/foldover`). Its socket is `$XDG_RUNTIME_DIR/foldover/s`
  on a desktop login. Other programs running as your user can use the API.
- Folder identity, recovery and archives use the shared engine. See the
  [sync guide](../README.md#sync). Mount shares before using them and keep
  the same mount point. Foldover does not mount them on Linux.
- The Flatpak stores its catalog under `~/.var/app/ch.lkmc.foldover/data`.
- Keychain integration, macOS power and metered-network policies, Finder
  actions and the menu bar are Mac features.
