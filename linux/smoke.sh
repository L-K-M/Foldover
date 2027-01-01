#!/usr/bin/env bash
# Exercise the actual GTK window and a private, empty agent under Xvfb.
# Run after scripts/build.sh app. Keep rustup and Cargo usable with a fresh HOME.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
work="$(mktemp -d)"
agent=""
cleanup() {
  if [[ -n "$agent" ]]; then
    kill "$agent" 2>/dev/null || true
    wait "$agent" || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT
export HOME="$work" XDG_DATA_HOME="$work/data" XDG_RUNTIME_DIR="$work/run"
export XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache"
mkdir -m 700 "$work/run" "$work/A" "$work/B" "$work/C" "$work/D"
printf 'first version' > "$work/A/Notes <draft>.txt"
for i in {1..101}; do printf 'file %s' "$i" > "$work/A/file-$i"; done
dist/foldoverd &
agent=$!
for _ in {1..100}; do
  if dist/foldover status >/dev/null 2>&1; then break; fi
  sleep 0.1
done
dist/foldover status
export FOLDOVER_GTK_FIXTURE="$work" GTK_A11Y=none GSK_RENDERER=cairo G_DEBUG=fatal-warnings
dbus-run-session -- xvfb-run -a -s "-screen 0 1280x900x24" cargo test --locked -p foldover-gtk --features desktop -- --ignored
diff -r -x .foldover "$work/A" "$work/B"
