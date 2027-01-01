#!/usr/bin/env bash
#
# Build every Foldover artifact this host can build, and print one clear
# summary. The single local entry point; CI builds the same artifacts in
# .github/workflows/ci.yml.
#
#   core - the Rust binaries foldoverd and foldover (needs cargo)
#   app  - native desktop app (Xcode and XcodeGen on macOS, GTK 4.10
#          and libadwaita 1.5 development packages on Linux)
#
# Usage:
#   scripts/build.sh                # every target this host can build
#   scripts/build.sh core           # just this one (naming a target turns an
#                                   # infeasible target into an error, not a skip)
#   scripts/build.sh all            # both targets, all infeasible ones fail
#   scripts/build.sh --debug        # debug/Debug builds instead of release
#   scripts/build.sh --clean        # wipe build output first
#   scripts/build.sh --check        # print resolved config; build nothing
#   scripts/build.sh --install      # also install what this run built
#   scripts/build.sh --no-open      # do not open Finder or relaunch the app
#
# On Linux, app stages foldover-gtk, the agent, CLI and notices.
# --install builds and installs a local package with apt or dnf.
# It leaves starting the user service up to you.
#
# On macOS, --install replaces /Applications/Foldover.app with the app this run
# built. A running Foldover is quit first and reopened afterwards. Both
# it and a running background agent pin the installed code at launch and
# refuse the changed bundle until they restart (ADR 0006). Foldover
# restarts the agent itself: opened as a changed build, it registers the
# agent anew, since launchd will not start a rebuilt ad-hoc-signed agent
# under its old registration. Once the new app is in place the install
# succeeds; the summary says when Foldover needs opening to restart the
# agent.
# FOLDOVER_APPLICATIONS_DIR installs elsewhere, e.g. ~/Applications.
# core alone installs nothing.
#
# Every produced artifact is copied into dist/ at the repo root (one
# folder with the final outputs), and on macOS dist/ is opened in the
# Finder when anything landed there, unless --no-open is set.
#
# Apple builds target macOS 27 on Apple silicon and sign ad hoc
# (CODE_SIGN_IDENTITY=-). Downloaded builds need the quarantine-removal
# command in README.md; Developer ID and notarization are not used.
#
# Exit status is non-zero if any requested target fails to build. Targets
# that cannot build on this host are reported as skipped, and only fail
# the run when named explicitly.
set -uo pipefail

# Absolute path to this script: usage() must find it after the cd
# below, even when invoked via a relative path from a subdirectory.
SELF="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

PROFILE="release"
CLEAN=false
CHECK=false
INSTALL=false
OPEN_GUI=true
declare -a REQUESTED=()
EXPLICIT=0

usage() {
  # Print the leading comment block (the file header), minus the shebang.
  awk 'NR==1 && /^#!/ {next} /^#/ {sub(/^# ?/,""); print; next} {exit}' "$SELF"
  exit "${1:-0}"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) usage 0 ;;
    --debug) PROFILE="debug"; shift ;;
    --clean) CLEAN=true; shift ;;
    --check) CHECK=true; shift ;;
    --install) INSTALL=true; shift ;;
    --no-open) OPEN_GUI=false; shift ;;
    core|app) REQUESTED+=("$1"); EXPLICIT=1; shift ;;
    all) REQUESTED=(core app); EXPLICIT=1; shift ;;
    *) echo "unknown argument: $1" >&2; usage 1 ;;
  esac
done

if [[ ${#REQUESTED[@]} -eq 0 ]]; then
  REQUESTED=(core app)
fi

case "$(uname -s)" in
  Darwin) HOST="macos" ;;
  Linux) HOST="linux" ;;
  MINGW*|MSYS*|CYGWIN*) HOST="windows" ;;
  *) HOST="unknown" ;;
esac

# The committed workspace version, from the same field
# scripts/sync-cargo-version.sh rewrites on a release.
VERSION=""
if [[ -f Cargo.toml ]]; then
  VERSION="$(sed -nE '/^\[workspace\.package\]/,/^\[/ s/^[[:space:]]*version[[:space:]]*=[[:space:]]*"([^"]*)".*/\1/p' Cargo.toml | head -n 1)"
fi
[[ -n "$VERSION" ]] || VERSION="unknown"

echo "Foldover build"
echo "  host:    $HOST ($(uname -s))"
echo "  profile: $PROFILE"
echo "  version: $VERSION"
echo "  targets: ${REQUESTED[*]}"
echo

have() { command -v "$1" >/dev/null 2>&1; }

declare -a RESULTS=()
record() { RESULTS+=("$1"); }

DIST="$ROOT/dist"
STAGED=0
# Targets this run built, in order; --install acts on these only.
declare -a BUILT=()
stage() {
  local src="$1"
  local name="${2:-$(basename "$1")}"
  mkdir -p "$DIST" || return 1
  rm -rf "${DIST:?}/$name" || return 1
  cp -R "$src" "$DIST/$name" || return 1
  STAGED=$((STAGED + 1))
  echo "-- staged dist/$name"
}

was_named() {
  [[ $EXPLICIT -eq 1 ]] || return 1
  local t
  for t in "${REQUESTED[@]}"; do [[ "$t" == "$1" ]] && return 0; done
  return 1
}

# Skip a target: a soft skip on a default run, a hard error when named.
skip_or_fail() {
  local target="$1" reason="$2"
  if was_named "$target" || { $INSTALL && [[ "$target" == app && "$HOST" == linux ]]; }; then
    echo "!! $target: cannot build on this host - $reason" >&2
    record "$target: FAILED ($reason)"
    return 1
  fi
  echo ".. $target: skipped - $reason"
  record "$target: skipped ($reason)"
  return 0
}

# ---------------------------------------------------------------------------
build_core() {
  echo "==> core (Rust workspace)"

  local -a args=(-p foldoverd -p foldover-cli)
  local profile_dir="debug"
  if [[ "$PROFILE" == "release" ]]; then
    args+=(--release)
    profile_dir="release"
  fi

  # --check answers "what would this run do", so it reports the plan
  # even on a host that could not carry it out.
  if $CHECK; then
    echo "-- would run: cargo build ${args[*]}"
    echo "-- would stage: dist/foldoverd, dist/foldover"
    record "core: checked (would build $PROFILE)"
    return 0
  fi

  if ! have cargo; then skip_or_fail core "cargo not found (see https://rustup.rs)"; return; fi
  if [[ ! -f Cargo.toml ]]; then
    skip_or_fail core "no Cargo.toml at the repo root"; return
  fi

  if $CLEAN; then
    echo "-- cargo clean -p foldoverd -p foldover-cli"
    cargo clean -p foldoverd -p foldover-cli \
      || { record "core: FAILED (clean)"; return 1; }
  fi

  echo "-- cargo build ${args[*]}"
  if ! cargo build "${args[@]}"; then
    echo "!! core: cargo build failed" >&2
    record "core: FAILED (cargo)"; return 1
  fi

  local bin
  for bin in foldoverd foldover; do
    local src="${CARGO_TARGET_DIR:-target}/$profile_dir/$bin"
    if [[ ! -f "$src" ]]; then
      echo "!! core: expected binary $src missing after build" >&2
      record "core: FAILED (artifact $bin not found)"
      return 1
    fi
    if ! stage "$src" "$bin"; then
      echo "!! core: failed to stage $src" >&2
      record "core: FAILED (staging)"; return 1
    fi
  done
  BUILT+=(core)
  record "core: built ($PROFILE) -> dist/foldoverd, dist/foldover"
}

# ---------------------------------------------------------------------------
build_linux_app() {
  echo "==> app (Linux)"
  local -a args=(--locked -p foldover-gtk -p foldoverd -p foldover-cli --features "foldover-gtk/desktop,foldoverd/linux-keyring")
  [[ "$PROFILE" == release ]] && args+=(--release)
  if $CHECK; then
    echo "-- would run: cargo build ${args[*]}"
    echo "-- would stage: dist/foldover-gtk, dist/foldoverd, dist/foldover and license notices"
    $INSTALL && echo "-- would install: local package with apt or dnf"
    record "app: checked (would build $PROFILE)"
    return 0
  fi
  if ! have cargo || ! have python3 || ! have pkg-config || ! pkg-config --exists 'gtk4 >= 4.10' 'libadwaita-1 >= 1.5' libsecret-1; then
    skip_or_fail app "needs cargo, python3, pkg-config, libsecret, GTK 4.10+ and libadwaita 1.5+ development files"
    return
  fi
  if $CLEAN; then
    cargo clean -p foldover-gtk -p foldoverd -p foldover-cli || return 1
  fi
  cargo build "${args[@]}" || { record "app: FAILED (cargo)"; return 1; }
  local bin
  for bin in foldover-gtk foldoverd foldover; do
    stage "${CARGO_TARGET_DIR:-target}/$PROFILE/$bin" "$bin" || return 1
  done
  python3 scripts/rust-notices.py -p foldover-gtk -p foldoverd -p foldover-cli \
    --features "foldover-gtk/desktop,foldoverd/linux-keyring" --target host --title Foldover \
    --overrides licenses/rust-overrides.json --own-license Unlicense \
    --out "$DIST/Third-Party-Notices.txt" --rust-std "$DIST/Rust-Licenses.html" \
    || { record "app: FAILED (licenses)"; return 1; }
  BUILT+=(app)
  record "app: built ($PROFILE) -> dist/foldover-gtk"
}

install_linux_app() {
  local -a elevate=()
  if [[ $EUID != 0 ]]; then elevate=(sudo); fi
  if [[ -f /etc/fedora-release ]]; then
    bash linux/package-rpm.sh "$VERSION" || return 1
    local package
    package="$DIST/foldover-$VERSION-1$(rpm --eval '%{?dist}').$(uname -m).rpm"
    local action=install
    if rpm -q "$(rpm -qp "$package")" >/dev/null 2>&1; then
      action=reinstall
    fi
    "${elevate[@]}" dnf "$action" "$package" || return 1
  elif ! bash linux/package.sh "$VERSION" ||
     ! "${elevate[@]}" apt-get install --reinstall "$DIST/foldover_${VERSION}_$(dpkg --print-architecture).deb"; then
    record "install app: FAILED (Debian package)"
    return 1
  fi
  record "install app: ok (/usr/bin/foldover-gtk)"
}

build_app() {
  if [[ "$HOST" == linux ]]; then build_linux_app; return; fi
  echo "==> app (macOS)"

  local config="Release"
  if [[ "$PROFILE" == "debug" ]]; then
    config="Debug"
  fi
  # Under build/, which .gitignore covers, and shared by every app build
  # on this host so SwiftPM and xcodebuild reuse their caches.
  local derived="$ROOT/build/DerivedData"

  if $CHECK; then
    echo "-- would run: cargo xtask ffi"
    echo "-- would run: xcodegen generate --spec apple/project.yml"
    echo "-- would run: xcodebuild -project apple/Foldover.xcodeproj -scheme Foldover -configuration $config -derivedDataPath $derived CODE_SIGN_IDENTITY=- build"
    echo "-- would stage: dist/Foldover.app"
    $INSTALL && echo "-- would install: $APPLICATIONS_DIR/Foldover.app"
    record "app: checked (would build $config)"
    return 0
  fi

  if [[ "$HOST" != "macos" ]]; then
    skip_or_fail app "macOS is required (Xcode, SwiftUI, the UniFFI XCFramework)"; return
  fi
  if ! have cargo; then skip_or_fail app "cargo not found (cargo xtask ffi builds the core)"; return; fi
  if ! have xcodebuild; then skip_or_fail app "Xcode (xcodebuild) not found"; return; fi
  if ! have xcodegen; then
    skip_or_fail app "XcodeGen not found - install it with: brew install xcodegen"; return
  fi

  if $CLEAN; then
    echo "-- removing $derived and apple/Foldover.xcodeproj"
    rm -rf "$derived" apple/Foldover.xcodeproj
  fi

  # The UniFFI XCFramework and Swift bindings must exist before
  # xcodebuild resolves the FoldoverCore package.
  echo "-- cargo xtask ffi"
  if ! cargo xtask ffi; then
    echo "!! app: cargo xtask ffi failed" >&2
    record "app: FAILED (xtask ffi)"; return 1
  fi

  # The .xcodeproj is generated and gitignored; regenerate it here so a
  # fresh clone builds without a manual step.
  echo "-- xcodegen generate --spec apple/project.yml"
  if ! xcodegen generate --spec apple/project.yml; then
    echo "!! app: xcodegen failed" >&2
    record "app: FAILED (xcodegen)"; return 1
  fi

  echo "-- xcodebuild ($config)"
  if ! xcodebuild -project apple/Foldover.xcodeproj \
       -scheme Foldover -configuration "$config" \
       -derivedDataPath "$derived" \
       CODE_SIGN_IDENTITY=- build; then
    echo "!! app: xcodebuild failed" >&2
    record "app: FAILED (xcodebuild)"; return 1
  fi

  local built="$derived/Build/Products/$config/Foldover.app"
  if [[ ! -d "$built" ]]; then
    echo "!! app: built Foldover.app not found under $derived" >&2
    record "app: FAILED (product not found)"; return 1
  fi

  if ! stage "$built" "Foldover.app"; then
    echo "!! app: failed to stage $built as dist/Foldover.app" >&2
    record "app: FAILED (staging)"; return 1
  fi
  BUILT+=(app)
  record "app: built ($config) -> dist/Foldover.app"
}

# ---------------------------------------------------------------------------
APPLICATIONS_DIR="${FOLDOVER_APPLICATIONS_DIR:-/Applications}"
# Drop trailing slashes: macOS reports the running app as
# ~/Applications/Foldover.app, which ~/Applications//Foldover.app misses.
APPLICATIONS_DIR="${APPLICATIONS_DIR%"${APPLICATIONS_DIR##*[!/]}"}"
APP_QUIT_SECONDS=10

# Escape $1 for use as a literal inside an extended regular expression.
ere_literal() { printf '%s' "$1" | sed 's/[][\.^$*+?(){}|]/\\&/g'; }

# Wait for this user's processes matching $1 to exit; non-zero on timeout.
wait_for_exit() {
  local pattern="$1" waited=0
  while pgrep -U "$UID" -f "$pattern" >/dev/null; do
    if [[ $waited -ge $APP_QUIT_SECONDS ]]; then return 1; fi
    sleep 1
    waited=$((waited + 1))
  done
}

# Replace the installed app with dist/Foldover.app. The copy lands next
# to the destination first, so the swap is two renames on one volume and
# a failed copy leaves the installed app untouched.
install_app() {
  if [[ "$HOST" == linux ]]; then install_linux_app; return; fi
  local dest="$APPLICATIONS_DIR/Foldover.app"
  local incoming="$APPLICATIONS_DIR/.Foldover.app.incoming"
  local outgoing="$APPLICATIONS_DIR/.Foldover.app.outgoing"
  # This user's copy of the installed app only, e.g.
  # ^/Applications/Foldover\.app/Contents/MacOS/Foldover( |$)
  local running
  running="^$(ere_literal "$dest/Contents/MacOS/Foldover")( |\$)"
  echo "==> install app"

  # A run killed between the two renames below leaves the previous app
  # only in $outgoing: put it back before anything is deleted.
  if [[ ! -e "$dest" && -e "$outgoing" ]] && ! mv "$outgoing" "$dest"; then
    record "install app: FAILED (the previous app is stranded at $outgoing)"
    return 1
  fi

  local agent_label="ch.lkmc.foldover.agent"
  local installed_plist="$dest/Contents/Library/LaunchAgents/ch.lkmc.foldover.agent.plist"
  if [[ -f "$installed_plist" ]]; then
    agent_label="$(python3 - "$installed_plist" <<'PY'
import plistlib
import re
import sys
with open(sys.argv[1], "rb") as stream:
    label = plistlib.load(stream)["Label"]
if not re.fullmatch(r"ch\.lkmc\.foldover\.agent(?:\.[0-9a-f]{40})?", label):
    raise RuntimeError("Installed agent has an invalid launchd label")
print(label)
PY
)" || { record "install app: FAILED (cannot read the installed agent label)"; return 1; }
  fi
  local agent="gui/$UID/$agent_label"

  echo "-- copying dist/Foldover.app next to $dest"
  if ! rm -rf "$incoming" "$outgoing" || ! ditto "$DIST/Foldover.app" "$incoming"; then
    rm -rf "$incoming"
    echo "!! install app: cannot write $APPLICATIONS_DIR" >&2
    record "install app: FAILED (cannot write $APPLICATIONS_DIR; FOLDOVER_APPLICATIONS_DIR=~/Applications installs there)"
    return 1
  fi

  local reopen=false
  if pgrep -U "$UID" -f "$running" >/dev/null; then
    echo "-- quitting Foldover"
    reopen=true
    pkill -TERM -U "$UID" -f "$running"
    if ! wait_for_exit "$running"; then
      rm -rf "$incoming"
      echo "!! install app: Foldover did not quit within ${APP_QUIT_SECONDS}s" >&2
      record "install app: FAILED (Foldover did not quit; quit it and rerun)"
      return 1
    fi
  fi

  if [[ -e "$dest" ]] && ! mv "$dest" "$outgoing"; then
    rm -rf "$incoming"
    record "install app: FAILED (cannot move the installed app aside)"
    return 1
  fi
  if ! mv "$incoming" "$dest"; then
    rm -rf "$incoming"
    if [[ -e "$outgoing" ]] && ! mv "$outgoing" "$dest"; then
      record "install app: FAILED (cannot move the new app into place; the previous app is at $outgoing)"
      return 1
    fi
    record "install app: FAILED (cannot move the new app into place)"
    return 1
  fi
  rm -rf "$outgoing"
  echo "-- installed $dest"

  # The agent is left to Foldover, which restarts it by registering it
  # anew when it opens as a changed build. launchd ties a registered
  # agent to the code hash it had at registration, and a rebuilt
  # ad-hoc-signed agent has a new one, so restarting it here would stop
  # the old agent and leave launchd unable to start the new one. Until
  # Foldover opens, a running agent keeps the old code.
  local agent_loaded=false
  if launchctl print "$agent" >/dev/null 2>&1; then agent_loaded=true; fi

  local reopened=false
  if $reopen && $OPEN_GUI; then
    echo "-- reopening Foldover"
    if open "$dest"; then
      reopened=true
    else
      echo "!! install app: Foldover did not reopen" >&2
    fi
  fi

  local note=""
  if $reopen && ! $reopened && $OPEN_GUI; then note=", but Foldover did not reopen"; fi
  if $agent_loaded; then
    if $reopened; then
      echo "-- Foldover restarts the background agent as it opens"
    else
      note="$note; open Foldover to restart the background agent"
    fi
  fi
  record "install app: ok ($dest)$note"
}

install_core() {
  local reason="Foldover.app embeds its own agent and CLI"
  [[ "$HOST" == "macos" ]] || reason="use app --install on Debian or run dist/foldoverd and dist/foldover"
  echo ".. install core: skipped - $reason"
  record "install core: skipped ($reason)"
}

# ---------------------------------------------------------------------------
FAILED=0
for target in "${REQUESTED[@]}"; do
  case "$target" in
    core) build_core || FAILED=1 ;;
    app) build_app || FAILED=1 ;;
  esac
  echo
done

if $INSTALL; then
  for target in ${BUILT[@]+"${BUILT[@]}"}; do
    case "$target" in
      core) install_core ;;
      app) install_app || FAILED=1 ;;
    esac
    echo
  done
fi

echo "Summary"
for line in "${RESULTS[@]}"; do echo "  $line"; done

if [[ "$STAGED" -gt 0 ]]; then
  echo "  artifacts: $DIST"
  if $OPEN_GUI && [[ "$(uname -s)" == "Darwin" ]]; then open "$DIST"; fi
fi

exit "$FAILED"
