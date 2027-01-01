#!/usr/bin/env python3
"""Pair two local agents with isolated login keyrings, then restart both."""

import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

DIST = Path(__file__).resolve().parents[1] / "dist"


def eventually(check):
    for _ in range(100):
        if check():
            return
        time.sleep(0.1)
    raise RuntimeError("Timed out waiting for the local agents")


def stop(process):
    if process.poll() is None:
        process.terminate()
    process.wait(timeout=10)


class Desktop:
    def __init__(self, folder):
        self.folder = folder
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("GNOME_KEYRING_", "DBUS_SESSION_"))}
        self.env.update(HOME=str(folder), XDG_RUNTIME_DIR=str(folder / "run"),
                        XDG_DATA_HOME=str(folder / "data"), XDG_CONFIG_HOME=str(folder / "config"),
                        XDG_CACHE_HOME=str(folder / "cache"))
        (folder / "run").mkdir(mode=0o700, parents=True)
        self.agent = None

    def cli(self, *args):
        return subprocess.check_output([DIST / "foldover", *args], env=self.env, timeout=15,
                                       stderr=subprocess.PIPE)

    def peers(self, *args):
        return json.loads(self.cli("peers", *args))

    def start(self):
        self.agent = subprocess.Popen([DIST / "foldoverd"], env=self.env)
        eventually(lambda: subprocess.run(
            [DIST / "foldover", "status"], env=self.env, timeout=5,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0)

    def restart(self):
        stop(self.agent)
        self.start()

    def __enter__(self):
        self.bus = subprocess.Popen(
            ["dbus-daemon", "--session", "--nofork", "--print-address=1"],
            stdout=subprocess.PIPE, env=self.env, text=True)
        self.env["DBUS_SESSION_BUS_ADDRESS"] = self.bus.stdout.readline().strip()
        try:
            subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"],
                           input=secrets.token_hex(32).encode(), env=self.env,
                           stdout=subprocess.DEVNULL, check=True, timeout=10)
            self.start()
            return self
        except BaseException:
            self.__exit__()
            raise

    def __exit__(self, *_):
        if self.agent:
            stop(self.agent)
        stop(self.bus)


def pair(a, b):
    assert a.peers()["device"] is None
    left = a.peers("start")["device"]
    listening = b.peers("open")
    right = listening["device"]
    assert left != right
    port = listening["pairing"].rsplit(":", 1)[1]
    request = a.peers("pair", right, f"127.0.0.1:{port}")
    eventually(lambda: b.peers()["pending"])
    other, = b.peers()["pending"]
    assert (request["device"], other["device"]) == (right, left)
    assert request["code"] == other["code"]
    a.peers("confirm", right)
    assert not a.peers()["devices"]
    b.peers("confirm", left)
    eventually(lambda: a.peers()["devices"] and b.peers()["devices"])
    folder = b.folder / "Fieldwork"
    folder.mkdir()
    share = json.loads(b.cli("shares", "add", left, folder, folder.name))
    a.restart()
    b.restart()
    for desktop, own, other in [(a, left, right), (b, right, left)]:
        status = desktop.peers("start")
        assert status["device"] == own
        assert status["devices"][0]["device"] == other
    assert json.loads(b.cli("shares"))["id"] == share["id"]
    b.cli("shares", "remove", share["id"])
    assert not a.peers("revoke", right)["devices"]
    print("Both identities, pairing and sharing survived agent restarts.")


with tempfile.TemporaryDirectory() as root:
    unavailable = Desktop(Path(root) / "unavailable")
    unavailable.env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={root}/missing"
    try:
        unavailable.start()
        try:
            unavailable.peers("start")
        except subprocess.CalledProcessError as failure:
            assert b"keyring" in failure.stderr
        else:
            raise AssertionError("Never use an ephemeral identity when the keyring fails")
    finally:
        stop(unavailable.agent)
    with Desktop(Path(root) / "left") as first, Desktop(Path(root) / "right") as second:
        pair(first, second)
