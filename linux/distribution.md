# Linux packaging and updates

Foldover delegates updates to the software manager. A standalone download
does not register a Foldover repository. A distributor can offer a signed
source for automatic checks. The user's policy determines when updates
install. Foldover never downloads or replaces its own executable.

## Prepare a channel

Start with a tested [native build](README.md#build-from-source). Package each
distribution and architecture separately. Use increasing versions and keep
the same app ID, branch, repository URL and signing identity across updates.
Use an isolated staging directory for each channel. For later builds, start
with a copy of the last successful repository so old clients can still fetch
the objects referenced by cached metadata.

The examples use a public HTTPS base URL in `BASE` and the full fingerprint of
an existing OpenPGP signing key in `KEY`. Keep the signing key outside the
staging directory. These commands only prepare files locally.

### Fedora

Install `rpm-sign`, `createrepo_c` and `gnupg2`. With one release RPM in
`dist/`, run the following command.

```sh
bash linux/package-repo.sh staging/fedora45 "$BASE/fedora45" "$KEY" dist/foldover-*.rpm
```

This signs the RPM and repository metadata. Distribute `foldover.asc` and
`foldover.repo` together. After verifying the fingerprint independently,
install the public key as `/etc/pki/rpm-gpg/foldover.asc` and the repository
file as `/etc/yum.repos.d/foldover.repo`. Both signature checks stay enabled.
Users can then install with `sudo dnf install foldover`.

### Debian and Ubuntu

Install `apt-utils` and `gnupg`. With one release package in `dist/`, run
the following command.

```sh
bash linux/package-repo.sh staging/debian13 "$BASE/debian13" "$KEY" dist/foldover_*.deb
```

The signed InRelease file authenticates the package index and package
hashes. Distribute `foldover.asc` and `foldover.sources` together. After
verifying the fingerprint independently, install the public key as
`/usr/share/keyrings/foldover.asc` and the source as
`/etc/apt/sources.list.d/foldover.sources`. Keep both readable by APT.
Run `sudo apt update` and `sudo apt install foldover`.

### Flatpak

On Ubuntu 24.04 or Debian 13, install `flatpak`, `appstream-compose` and
`gnupg`. Run `scripts/build.sh app` first. For a standalone bundle use
`bash linux/package-flatpak.sh`. To create a signed repository instead,
run the following command.

```sh
bash linux/package-flatpak.sh staging/flatpak "$BASE/flatpak" "$KEY"
```

Offer `dist/ch.lkmc.foldover.flatpakref` over HTTPS. Explain before
installation that this adds the Foldover source and offers Flathub for
the GNOME runtime. The reference includes the public key. The sandbox
uses the document portal for folder grants, with no host commands.

## Verify before publishing

On disposable clients, install from the staged source, save a folder pair,
deploy the next version to staging and update through the same source.
Check that the launcher, pair and archives survive. Check that modified
metadata fails verification. For native packages, close and reopen Foldover
after updating and choose **Restart agent** when it reports that the agent
still runs the previous version. Check that a sync started before the update
resumes afterwards. For Flatpak, reopen the app. Check removal separately.

Only publish an authorized release. Upload new payloads before switching
metadata, keep the previous repository available for rollback and check
the public URLs as a signed-out user. Tell users how to disable the source
and announce key rotations through an independently trusted channel.
