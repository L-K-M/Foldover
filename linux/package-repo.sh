#!/usr/bin/env bash
# Prepare a private staging directory for one native package channel.
# No uploads, system key imports or changes to the package manager.
set -euo pipefail
if [[ $# != 4 || ! $2 =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?(/[a-zA-Z0-9._/-]*)?$ || ! $3 =~ ^[[:xdigit:]]{40}$ ]]; then
  echo 'usage: bash linux/package-repo.sh STAGING_DIR HTTPS_URL SIGNING_FINGERPRINT FILE.deb|FILE.rpm' >&2
  exit 2
fi
url="${2%/}"
key="$3"
file="$(realpath "$4")"
mkdir -p "$1"
cd "$1"
mkdir -p packages
gpg --batch --armor --export "$key" >foldover.asc
test -s foldover.asc
sign() {
  gpg --batch --yes --local-user "$key" --armor "$@"
}

case "$file" in
  *.rpm)
    test "$(rpm -qp --queryformat '%{NAME}' "$file")" = foldover
    rpm="packages/$(rpm -qp --queryformat '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm' "$file")"
    test ! -e "$rpm"
    cp "$file" "$rpm"
    rpmsign --define "_openpgp_sign_id $key" --addsign "$rpm"
    createrepo_c --update --retain-old-md 2 .
    sign --detach-sign repodata/repomd.xml
    cat >foldover.repo <<REPO
[foldover]
name=Foldover
baseurl=$url
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/foldover.asc
REPO
    ;;
  *.deb)
    test "$(dpkg-deb -f "$file" Package)" = foldover
    deb="packages/foldover_$(dpkg-deb -f "$file" Version)_$(dpkg-deb -f "$file" Architecture).deb"
    test ! -e "$deb"
    cp "$file" "$deb"
    apt-ftparchive packages packages >Packages
    gzip -nkf Packages
    # Use a temporary name so the prior release is never indexed.
    apt-ftparchive -o APT::FTPArchive::Release::Origin=Foldover release . >Release.new
    mv Release.new Release
    sign --output InRelease --clearsign Release
    cat >foldover.sources <<REPO
Types: deb
URIs: $url/
Suites: ./
Signed-By: /usr/share/keyrings/foldover.asc
REPO
    ;;
  *) echo 'Expected a Foldover RPM or Debian package.' >&2; exit 2 ;;
esac
