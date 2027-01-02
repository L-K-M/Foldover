#!/usr/bin/env bash
# Exercise the actual GTK window and a private, empty agent under Xvfb.
# Run after scripts/build.sh app. Keep rustup and Cargo usable with a fresh HOME.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
work="$(mktemp -d)"
agent=""
server=""
cleanup() {
  for process in "$agent" "$server"; do
    if [[ -n "$process" ]]; then
      kill "$process" 2>/dev/null || true
      wait "$process" || true
    fi
  done
  rm -rf "$work"
}
trap cleanup EXIT
export HOME="$work" XDG_DATA_HOME="$work/data" XDG_RUNTIME_DIR="$work/run"
export XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache"
mkdir -m 700 "$work/run" "$work/A" "$work/B" "$work/C" "$work/D"
printf 'first version' > "$work/A/Notes <draft>.txt"
for i in {1..101}; do printf 'file %s' "$i" > "$work/A/file-$i"; done
# An SFTP server on this computer, started by this user, so the pair
# editor's server browser lists real folders. ssh finds its configuration
# through the password database rather than $HOME, so the agent is shown
# this private home there; the server keeps the real one to log in with.
wrapper="$(find /usr/lib -maxdepth 2 -name libnss_wrapper.so -print -quit 2>/dev/null || true)"
sshd="$(command -v sshd || find /usr/sbin /sbin -maxdepth 1 -name sshd -print -quit 2>/dev/null || true)"
if [[ -n "$wrapper" && -n "$sshd" ]]; then
  ssh="$work/.ssh"
  mkdir -m 700 "$ssh"
  ssh-keygen -q -t ed25519 -N '' -f "$ssh/host_key"
  ssh-keygen -q -t ed25519 -N '' -f "$ssh/id_ed25519"
  cp "$ssh/id_ed25519.pub" "$ssh/authorized_keys"
  printf 'Host 127.0.0.1\n  IdentityFile %s\n  UserKnownHostsFile %s\n  IdentitiesOnly yes\n' \
    "$ssh/id_ed25519" "$ssh/known_hosts" >"$ssh/config"
  # The server reads no system configuration, which this user cannot read
  # all of: it serves SFTP itself, takes no passwords and skips its
  # ownership check, which /tmp's permissions would fail.
  "$sshd" -f /dev/null -D -h "$ssh/host_key" -p 2222 -o ListenAddress=127.0.0.1 \
    -o UsePAM=no -o PasswordAuthentication=no -o PidFile=none -o StrictModes=no \
    -o "AuthorizedKeysFile=$ssh/authorized_keys" -o "Subsystem sftp internal-sftp" \
    -E "$ssh/log" &
  server=$!
  # Only this server counts: its process must be alive, and the key the
  # scan sees must be the one generated above, not another server's.
  host_key="$(ssh-keygen -y -f "$ssh/host_key" | awk '{print $2}')"
  ready=false
  for _ in {1..100}; do
    if ! kill -0 "$server" 2>/dev/null; then
      break
    fi
    if ssh-keyscan -t ed25519 -p 2222 127.0.0.1 2>/dev/null | grep -v '^#' >"$ssh/known_hosts" &&
      [[ -s "$ssh/known_hosts" ]] && grep -Fq -- "$host_key" "$ssh/known_hosts"; then
      ready=true
      break
    fi
    sleep 0.1
  done
  if [[ "$ready" != true ]]; then
    echo "sshd did not start on 127.0.0.1:2222:" >&2
    if [[ -f "$ssh/log" ]]; then cat "$ssh/log" >&2; fi
    exit 1
  fi
  user="$(id -un)" uid="$(id -u)" group="$(id -g)"
  {
    [[ "$uid" == 0 ]] || printf 'root:x:0:0:root:/root:/bin/bash\n'
    printf '%s:x:%s:%s::%s:/bin/bash\n' "$user" "$uid" "$group" "$work"
  } >"$work/passwd"
  {
    [[ "$uid" == 0 ]] || printf 'root:x:0:\n'
    printf '%s:x:%s:\n' "$user" "$group"
  } >"$work/group"
  export LD_PRELOAD="$wrapper" NSS_WRAPPER_PASSWD="$work/passwd" NSS_WRAPPER_GROUP="$work/group"
  address="sftp://$user@127.0.0.1:2222$work"
  export FOLDOVER_SFTP_ADDRESS="$address"
elif [[ -z "$wrapper" ]]; then
  echo "libnss_wrapper not found; the server browser is checked against a refused connection only"
else
  echo "sshd not found; the server browser is checked against a refused connection only"
fi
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
