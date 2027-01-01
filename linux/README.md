# Foldover for Linux

Foldover compares two folders and lets you review the changes before syncing.
Use local disks, already mounted shares or an SFTP server accessible with
your SSH keys. This is a preview build. Keep independent backups.

## Install on Debian 13 or Ubuntu 24.04

Use a package built for your distribution and CPU architecture.
In the directory containing that package, run the following command.

```sh
sudo apt install ./foldover_*.deb
```

Open **Foldover** from the application menu. Choose **Start agent** to run it
for this login. The agent keeps working after the window closes. To start
it automatically at future logins, run `systemctl --user enable --now foldoverd.service`.
Use `systemctl --user disable --now foldoverd.service` to stop it and
turn off automatic startup. Stopping the agent interrupts running jobs.

This local package adds no software repository. To update, finish any
active jobs, close Foldover, install the newer package and run
`systemctl --user daemon-reload` followed by
`systemctl --user try-restart foldoverd.service`.
For a rebuild with the same version, add `--reinstall` to the install command.
Remove the package with `sudo apt remove foldover` after stopping the agent.
Removal leaves your folders, archives and saved pairs in place.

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
   any conflicts. Use **Options** on a row to skip it once or choose a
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

## Build from source

From the repository root, with rustup and the
[pinned toolchain](../rust-toolchain.toml) available, run the following.

```sh
sudo apt install build-essential pkg-config python3 libgtk-4-dev libadwaita-1-dev dpkg-dev
scripts/build.sh app --install
```

To build the package without installing, run `scripts/build.sh app` followed by
`bash linux/package.sh "$(dist/foldoverd --version | cut -d' ' -f2)"`.
The package in `dist/` includes the desktop launcher, user service, CLI and
license notices. The installed notices are in `/usr/share/foldover/`.

Other distributions need GTK 4.10 or later, libadwaita 1.5 or later,
their development files, a C toolchain, pkg-config and Python 3.
Run `scripts/build.sh app`, then start `dist/foldoverd` and
`dist/foldover-gtk` as the same unprivileged user in separate terminals.
The source build works without systemd when you run the agent yourself.
`scripts/build.sh core` still builds just the agent and CLI without GTK.

For the GTK smoke test, install `dbus-x11 xvfb xauth librsvg2-common adwaita-icon-theme`
and run `bash linux/smoke.sh` after building. It uses temporary folders
and an isolated agent. Unit tests run with
`cargo test --locked -p foldover-gtk --features desktop`.

## Scope and storage

- The agent stores data in `$XDG_DATA_HOME/foldover` (normally
  `~/.local/share/foldover`). Its socket is `$XDG_RUNTIME_DIR/foldover/s`
  on a desktop login. Other programs running as your user can use the API.
- Folder identity, recovery and archives use the shared engine. See the
  [sync guide](../README.md#sync). Mount shares before using them and keep
  the same mount point. Foldover does not mount them on Linux.
- Mac peer pairing, Keychain integration, macOS power and metered-network
  policies, Finder actions and the menu bar are Mac features. There is no
  Flatpak or automatic update channel for this preview.
