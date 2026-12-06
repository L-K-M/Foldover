#!/usr/bin/env python3
"""Exercise the built CLI and a real agent over a private Unix socket."""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import plistlib
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time


STARTUP_SECONDS = 10
COMMAND_SECONDS = 10
RETRY_SECONDS = 0.05
DISCONNECTED_CLIENTS = 64
METHOD_NOT_FOUND = -32601
PERMISSION_DENIED = -32002
PARSE_ERROR = -32700
# Keep the raw-wire fixture aligned with foldover_proto::local::PROTOCOL_VERSION.
PROTOCOL_VERSION = 25
VERSION_MISMATCH = -32001
ROOT_OVERLAP = -32006
STALE_REVISION = -32004
PAIR_NOT_FOUND = -32003
CONFLICT_EXIT = 4
# More than the protocol's first 100 preview items.
PAGED_CHANGES = 125
FORBIDDEN_ENTITLEMENTS = (
    "com.apple.security.get-task-allow",
    "com.apple.security.cs.debugger",
    "com.apple.security.cs.allow-jit",
    "com.apple.security.cs.allow-unsigned-executable-memory",
    "com.apple.security.cs.allow-dyld-environment-variables",
    "com.apple.security.cs.disable-library-validation",
    "com.apple.security.cs.disable-executable-page-protection",
)


def invoke(cli, endpoint, arguments=("status",)):
    return subprocess.run([str(cli), *arguments, "--socket", str(endpoint)],
                          capture_output=True, text=True, timeout=COMMAND_SECONDS)


def start(agent, cli, endpoint, environment):
    child = subprocess.Popen([str(agent), "--socket", str(endpoint)],
                             env=environment, stdout=subprocess.DEVNULL,
                             stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + STARTUP_SECONDS
        while time.monotonic() < deadline:
            status = invoke(cli, endpoint)
            if status.returncode == 0:
                if not any(state in status.stdout
                           for state in ("sync available", "syncing paused")):
                    raise RuntimeError(f"Unexpected CLI status: {status.stdout}")
                return child
            if child.poll() is not None:
                raise RuntimeError(f"Agent exited before startup: {child.stderr.read()}")
            time.sleep(RETRY_SECONDS)
        raise RuntimeError("Agent did not become reachable before the startup deadline")
    except BaseException:
        if child.poll() is None:
            child.kill()
        child.wait(timeout=COMMAND_SECONDS)
        if child.stderr is not None:
            child.stderr.close()
        raise


def exchange(endpoint, frames):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(COMMAND_SECONDS)
        connection.connect(str(endpoint))
        connection.sendall(frames)
        response = bytearray()
        while not response.endswith(b"\n"):
            chunk = connection.recv(4096)
            if not chunk:
                raise RuntimeError("Agent closed before a complete reply")
            response.extend(chunk)
        return json.loads(response)


def private_exchange(endpoint, method, params=None):
    frames = [{"jsonrpc": "2.0", "method": "session.hello", "id": "hello",
               "params": {"protocol_version": PROTOCOL_VERSION}},
              {"jsonrpc": "2.0", "method": method, "id": "private"}]
    if params is not None:
        frames[1]["params"] = params
    response = exchange(endpoint, json.dumps(frames).encode() + b"\n")
    return next(reply for reply in response if reply.get("id") == "private")


def configuration(cli, endpoint, directory, policy):
    listing = invoke(cli, endpoint, ("pairs",))
    if policy == "denied":
        if listing.returncode == 0 or "Installed peer identity is unavailable or no longer valid" not in listing.stderr:
            raise RuntimeError(f"Development client accessed private configuration: {listing}")
        return None
    if listing.returncode != 0 or listing.stdout.strip():
        raise RuntimeError(f"Initial catalog is not empty: {listing}")
    left, right = directory / "left", directory / "right"
    left.mkdir()
    right.mkdir()
    # Linux permits undecodable names; APFS requires a valid UTF-8 fixture.
    name = b"raw-\xff" if sys.platform == "linux" else "raw-é".encode()
    raw = os.path.join(os.fsencode(left), name)
    os.mkdir(raw)
    arguments = ("pairs", "add", "Photos", raw, str(right), "backup-left")
    created = invoke(cli, endpoint, arguments)
    if created.returncode != 0:
        raise RuntimeError(f"Pair creation failed: {created.stderr}")
    pair = json.loads(created.stdout)
    if pair["configuration"]["left_root"] != list(raw):
        raise RuntimeError("Pair creation changed raw root bytes")
    duplicate = invoke(cli, endpoint, arguments)
    if duplicate.returncode == 0 or str(ROOT_OVERLAP) not in duplicate.stderr:
        raise RuntimeError(f"Overlapping pair was not rejected: {duplicate}")
    update = ("pairs", "update", pair["id"], str(pair["revision"]), "Renamed",
              raw, str(right), "mirror-right")
    saved = invoke(cli, endpoint, update)
    if saved.returncode != 0 or json.loads(saved.stdout)["revision"] != pair["revision"] + 1:
        raise RuntimeError(f"Pair update failed: {saved}")
    stale = invoke(cli, endpoint, update)
    if stale.returncode == 0 or str(STALE_REVISION) not in stale.stderr:
        raise RuntimeError(f"Stale update was not rejected: {stale}")
    return json.loads(saved.stdout)


def synchronization(cli, endpoint, directory):
    left, right = directory / "docs-left", directory / "docs-right"
    left.mkdir()
    right.mkdir()
    (left / "note.txt").write_bytes(b"synced")
    created = invoke(cli, endpoint, ("pairs", "add", "Docs", str(left), str(right), "sync"))
    if created.returncode != 0:
        raise RuntimeError(f"Sync pair creation failed: {created.stderr}")
    pair = json.loads(created.stdout)["id"]

    preview = invoke(cli, endpoint, ("sync", pair, "--preview"))
    status = json.loads(preview.stdout) if preview.returncode == 0 else {}
    if status.get("state") != "previewed" or status["preview"]["counts"]["copies"] != 1:
        raise RuntimeError(f"Preview failed: {preview}")
    if (right / "note.txt").exists():
        raise RuntimeError("Preview wrote to an endpoint")
    token = status["preview"]["review_token"]
    reviewed = ("sync", pair, "--approve", "0", "0", "--review", token)
    for arguments, expected in [(reviewed, 1), (("sync", pair), 0)]:
        run = invoke(cli, endpoint, arguments)
        status = json.loads(run.stdout) if run.returncode == 0 else {}
        if status.get("state") != "finished" or status["result"]["copied"] != expected:
            raise RuntimeError(f"Sync run failed: {run}")
    if (right / "note.txt").read_bytes() != b"synced":
        raise RuntimeError("Sync did not copy the file")

    # A completed job with unresolved conflicts is not a successful sync.
    (left / "note.txt").write_bytes(b"left edit")
    (right / "note.txt").write_bytes(b"right edit")
    conflicted = invoke(cli, endpoint, ("sync", pair))
    status = json.loads(conflicted.stdout)
    if conflicted.returncode != CONFLICT_EXIT or status["result"]["conflicts"] != 1:
        raise RuntimeError(f"Conflicted sync reported the wrong outcome: {conflicted}")
    if (left / "note.txt").read_bytes() != b"left edit" or (right / "note.txt").read_bytes() != b"right edit":
        raise RuntimeError("Conflicted sync changed a version")
    return pair


def interrupt(child, cli, endpoint, database, pair, root):
    """Kill a real manual run after its first durable write batch."""
    paused = invoke(cli, endpoint, ("pairs", "pause", pair))
    if paused.returncode:
        raise RuntimeError(f"Cannot hold the pair's continuation for inspection: {paused.stderr}")
    # Several 256-row commits leave time to interrupt the run after a journaled batch.
    for index in range(2048):
        (root / f"interrupt-{index:04}").write_bytes(b"new")
    with subprocess.Popen([str(cli), "sync", pair, "--socket", str(endpoint)],
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as copying:
        try:
            deadline = time.monotonic() + 60
            with closing(sqlite3.connect(database, timeout=COMMAND_SECONDS)) as connection:
                while time.monotonic() < deadline:
                    row = connection.execute(
                        "SELECT started_ms FROM interrupted_run WHERE pair_id=? AND state='running' "
                        "AND trigger='manual' AND wrote=1", (bytes.fromhex(pair),)).fetchone()
                    if row is not None:
                        child.kill()
                        child.wait(timeout=COMMAND_SECONDS)
                        if marker(database, pair) != ("running", 0):
                            raise RuntimeError("The writing run finished before it was interrupted")
                        return row[0]
                    if copying.poll() is not None:
                        stdout, stderr = copying.communicate(timeout=COMMAND_SECONDS)
                        raise RuntimeError(
                            f"Writing sync exited {copying.returncode} before a journal batch: "
                            f"{stderr.strip() or stdout.strip()}")
                    time.sleep(0.01)
            raise RuntimeError("The writing run did not reach an interruptible journal batch")
        finally:
            if copying.poll() is None:
                copying.kill()
            copying.communicate(timeout=COMMAND_SECONDS)


def marker(database, pair):
    with closing(sqlite3.connect(database, timeout=COMMAND_SECONDS)) as connection:
        return connection.execute("SELECT state,unclean FROM interrupted_run WHERE pair_id=?",
                                  (bytes.fromhex(pair),)).fetchone()


def unreadable_interruption(agent, endpoint, environment, database):
    """The agent must establish interruption state before serving or scheduling."""
    with closing(sqlite3.connect(database)) as connection:
        connection.execute("ALTER TABLE interrupted_run RENAME TO unreadable_interrupted_run")
    try:
        try:
            refused = subprocess.run([str(agent), "--socket", str(endpoint)], env=environment,
                                     capture_output=True, text=True, timeout=COMMAND_SECONDS)
        except subprocess.TimeoutExpired as error:
            raise RuntimeError("Agent started with unreadable interruption state") from error
        if refused.returncode == 0 or "interrupted_run" not in refused.stderr:
            raise RuntimeError(f"Missing interruption state was not reported: {refused.stderr}")
    finally:
        with closing(sqlite3.connect(database)) as connection:
            connection.execute("ALTER TABLE unreadable_interrupted_run RENAME TO interrupted_run")


def interruption(cli, endpoint, database, pair, started):
    """After a restart, the sync the agent stopped during shows as
    interrupted until a person declines it (ADR 0055)."""
    found = marker(database, pair)
    if found != ("interrupted", 1):
        raise RuntimeError(f"A restart did not find the interrupted sync: {found}")
    # macOS refuses private calls from this unsigned client; the CLI has
    # no status command, so only other platforms read the status itself.
    if sys.platform != "darwin":
        reply = private_exchange(endpoint, "sync.status", {"id": pair})
        if reply.get("result") != {"state": "interrupted", "started": started, "resumes": True}:
            raise RuntimeError(f"A restart did not show the interrupted sync: {reply}")
    with closing(sqlite3.connect(database)) as connection:
        count = connection.execute("SELECT count(*) FROM run_journal WHERE pair_id=?",
                                   (bytes.fromhex(pair),)).fetchone()[0]
    if not count:
        raise RuntimeError("The interrupted sync lost its committed journal")
    declined = invoke(cli, endpoint, ("sync", pair, "--cancel"))
    status = json.loads(declined.stdout) if declined.returncode == 0 else {}
    if status.get("state") != "idle":
        raise RuntimeError(f"Declining the interrupted sync failed: {declined}")
    if marker(database, pair) is not None:
        raise RuntimeError("A declined sync is still recorded")
    with closing(sqlite3.connect(database)) as connection:
        after = connection.execute("SELECT count(*) FROM run_journal WHERE pair_id=?",
                                   (bytes.fromhex(pair),)).fetchone()[0]
    if after != count:
        raise RuntimeError(f"Declining the run changed its Undo journal: {count} rows to {after}")
    if sys.platform != "darwin":
        again = private_exchange(endpoint, "sync.status", {"id": pair})
        if again.get("result", {}).get("state") != "idle":
            raise RuntimeError(f"A declined sync still shows: {again}")


def restoration(cli, endpoint, directory):
    left, right = directory / "restore-left", directory / "restore-right"
    (left / "nested").mkdir(parents=True)
    right.mkdir()
    (left / "nested/note.txt").write_bytes(b"nested original")
    (left / "note.txt").write_bytes(b"original")
    created = invoke(cli, endpoint, ("pairs", "add", "Restore", str(left), str(right), "sync"))
    if created.returncode != 0:
        raise RuntimeError(f"Restore pair creation failed: {created}")
    pair = json.loads(created.stdout)["id"]
    preview = invoke(cli, endpoint, ("sync", pair, "--preview"))
    if preview.returncode != 0:
        raise RuntimeError(f"Restore preview failed: {preview}")
    token = json.loads(preview.stdout)["preview"]["review_token"]
    initial = invoke(cli, endpoint, ("sync", pair, "--approve", "0", "0", "--review", token))
    if initial.returncode != 0:
        raise RuntimeError(f"Restore fixture sync failed: {initial}")

    # Archive a replaced file and a deleted subtree through the real engine.
    (left / "note.txt").write_bytes(b"newer")
    (left / "nested/note.txt").unlink()
    (left / "nested").rmdir()
    synced = invoke(cli, endpoint, ("sync", pair))
    if synced.returncode != 0:
        raise RuntimeError(f"Archive fixture sync failed: {synced}")
    run = json.loads(synced.stdout)["result"]["archive"]
    (right / "nested").write_bytes(b"blocker")

    arguments = ("archive", pair, "right", run, "--put-back-all")
    partial = invoke(cli, endpoint, arguments)
    report = json.loads(partial.stdout)
    if partial.returncode != 1 or report["failure_count"] != 1 or report["beside"] != 1:
        raise RuntimeError(f"Partial restore reported the wrong outcome: {partial}")
    if (right / "nested").read_bytes() != b"blocker" or (right / "note.txt").read_bytes() != b"newer":
        raise RuntimeError("Restore overwrote newer contents")
    kept = right / ".foldover/archive" / run / "nested/note.txt"
    if kept.read_bytes() != b"nested original":
        raise RuntimeError("Failed restore lost the archived version")

    # A retry succeeds after the obstruction is removed.
    (right / "nested").unlink()
    restored = invoke(cli, endpoint, arguments)
    report = json.loads(restored.stdout)
    if restored.returncode != 0 or report["failure_count"] != 0 or report["restored"] != 1:
        raise RuntimeError(f"Successful restore reported the wrong outcome: {restored}")
    if (right / "nested/note.txt").read_bytes() != b"nested original":
        raise RuntimeError("Successful restore did not return the contents")


def preview_paging(cli, endpoint, directory):
    left, right = directory / "paging-left", directory / "paging-right"
    left.mkdir()
    right.mkdir()
    names = {f"item-{index:03}.txt" for index in range(PAGED_CHANGES)}
    for name in names:
        (left / name).write_bytes(b"preview only")
    created = invoke(cli, endpoint, ("pairs", "add", "Paging", str(left), str(right), "sync"))
    if created.returncode != 0:
        raise RuntimeError(f"Paging pair creation failed: {created}")
    pair = json.loads(created.stdout)["id"]

    for suffix in [(), ("copies",)]:
        listed = invoke(cli, endpoint, ("sync", pair, "--changes", *suffix))
        items = [json.loads(line) for line in listed.stdout.splitlines()]
        paths = [bytes(item["path"]).decode() for item in items]
        if listed.returncode != 0 or len(paths) != len(names) or set(paths) != names:
            raise RuntimeError(f"CLI lost or duplicated preview pages: {listed}")
    empty = invoke(cli, endpoint, ("sync", pair, "--changes", "archives"))
    if empty.returncode != 0 or empty.stdout.strip():
        raise RuntimeError(f"CLI ignored the preview kind filter: {empty}")
    if any((right / name).exists() for name in names):
        raise RuntimeError("Listing changes wrote to an endpoint")


def sync_all_results(cli, endpoint):
    catalog = invoke(cli, endpoint, ("pairs",))
    expected = {json.loads(line)["id"] for line in catalog.stdout.splitlines()}
    synced = invoke(cli, endpoint, ("sync", "--all"))
    results = [json.loads(line) for line in synced.stdout.splitlines()]
    ids = [result["id"] for result in results]
    # Docs is conflicted; the first-run pairs need approval. Conflicts win.
    if synced.returncode != CONFLICT_EXIT or len(ids) != len(expected) or set(ids) != expected:
        raise RuntimeError(f"Sync All exit {synced.returncode}, pair IDs {ids}; expected exit {CONFLICT_EXIT}, {expected}")


def verify_release_entitlements(agent, cli):
    bundle = agent.parents[3]
    if bundle.suffix != ".app" or cli.parents[3] != bundle:
        raise RuntimeError("Private macOS smoke requires helpers in one signed app bundle")
    for path in (bundle, agent, cli):
        signed = subprocess.run(["/usr/bin/codesign", "--display", "--xml", "--entitlements", "-", str(path)],
                                capture_output=True, timeout=COMMAND_SECONDS, check=True)
        entitlements = plistlib.loads(signed.stdout) if signed.stdout.strip() else {}
        if not isinstance(entitlements, dict):
            raise RuntimeError(f"Invalid signed entitlements: {path}")
        forbidden = sorted(set(entitlements).intersection(FORBIDDEN_ENTITLEMENTS))
        if forbidden:
            raise RuntimeError(f"Release code contains forbidden entitlements: {path}: {forbidden}")


def remove_configuration(cli, endpoint, pair):
    original = Path(os.fsdecode(bytes(pair["configuration"]["left_root"])))
    kept = original / "kept"
    kept.write_bytes(b"unchanged")
    detached = original.with_name("detached")
    original.rename(detached)
    stale = invoke(cli, endpoint, ("pairs", "remove", pair["id"], str(pair["revision"] - 1)))
    if stale.returncode == 0 or str(STALE_REVISION) not in stale.stderr:
        raise RuntimeError(f"Stale removal was not rejected: {stale}")
    removed = invoke(cli, endpoint, ("pairs", "remove", pair["id"], str(pair["revision"])))
    if removed.returncode != 0 or json.loads(removed.stdout) != pair:
        raise RuntimeError(f"Offline configuration removal failed: {removed}")
    if (detached / "kept").read_bytes() != b"unchanged":
        raise RuntimeError("Removing configuration changed endpoint data")
    missing = invoke(cli, endpoint, ("pairs", "show", pair["id"]))
    if missing.returncode == 0 or str(PAIR_NOT_FOUND) not in missing.stderr:
        raise RuntimeError(f"Removed pair is still available: {missing}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("agent", type=Path)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--configuration", choices=("required", "denied"), default="required")
    arguments = parser.parse_args()
    agent, cli = arguments.agent.resolve(), arguments.cli.resolve()
    if sys.platform == "darwin" and arguments.configuration == "required":
        verify_release_entitlements(agent, cli)
    with tempfile.TemporaryDirectory(prefix="foldover-agent-") as directory:
        home = Path(directory)
        environment = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / "data"))
        state = (home / "Library/Application Support/Foldover" if sys.platform == "darwin"
                 else home / "data/foldover")
        endpoint = Path(directory) / "s"
        child = start(agent, cli, endpoint, environment)
        try:
            duplicate = subprocess.run([str(agent), "--socket", str(endpoint)],
                                       env=environment, capture_output=True,
                                       text=True, timeout=COMMAND_SECONDS)
            if duplicate.returncode == 0 or "runtime lock" not in duplicate.stderr:
                raise RuntimeError(f"Second agent was not rejected: {duplicate.stderr}")

            other = Path(directory) / "other" / "s"
            duplicate = subprocess.run([str(agent), "--socket", str(other)],
                                       env=environment, capture_output=True,
                                       text=True, timeout=COMMAND_SECONDS)
            if duplicate.returncode == 0 or "state writer lock" not in duplicate.stderr:
                raise RuntimeError(f"A second socket bypassed state ownership: {duplicate.stderr}")
            for path, mode in [(state, 0o700), (state / "state.db", 0o600),
                               (state / "writer.lock", 0o600)]:
                if stat.S_IMODE(path.stat().st_mode) != mode:
                    raise RuntimeError(f"Unsafe state permissions: {path}")

            unknown = private_exchange(endpoint, "not.implemented")
            expected = PERMISSION_DENIED if sys.platform == "darwin" else METHOD_NOT_FOUND
            if unknown.get("error", {}).get("code") != expected:
                raise RuntimeError(f"Unimplemented privileged route was not closed: {unknown}")
            unnegotiated = exchange(endpoint, b'{"jsonrpc":"2.0","method":"pair.list","id":1}\n')
            expected = PERMISSION_DENIED if sys.platform == "darwin" else VERSION_MISMATCH
            if unnegotiated.get("error", {}).get("code") != expected:
                raise RuntimeError(f"Private route accepted an unnegotiated session: {unnegotiated}")
            pair = configuration(cli, endpoint, home, arguments.configuration)
            docs = None
            if pair is not None:
                docs = synchronization(cli, endpoint, home)
                restoration(cli, endpoint, home)
                preview_paging(cli, endpoint, home)
                sync_all_results(cli, endpoint)
            # Clients can close before the agent reads their kernel credentials.
            for _ in range(DISCONNECTED_CLIENTS):
                with socket.socket(socket.AF_UNIX) as connection:
                    connection.settimeout(COMMAND_SECONDS)
                    connection.connect(str(endpoint))
            reachable = invoke(cli, endpoint)
            if reachable.returncode != 0:
                raise RuntimeError(f"Disconnected clients stopped the agent: {reachable.stderr}")
            malformed = exchange(endpoint, b'{\n')
            if malformed.get("error", {}).get("code") != PARSE_ERROR:
                raise RuntimeError(f"Malformed request was not rejected: {malformed}")
            notification = b'{"jsonrpc":"2.0","method":"daemon.status"}\n'
            request = b'{"jsonrpc":"2.0","method":"daemon.status","id":null}\n'
            response = exchange(endpoint, notification + request)
            if "result" not in response or "id" not in response or response["id"] is not None:
                raise RuntimeError(f"Notification/null ID behavior is wrong: {response}")

            if docs is None:
                child.kill()
                child.wait(timeout=COMMAND_SECONDS)
            else:
                started = interrupt(child, cli, endpoint, state / "state.db", docs, home / "docs-left")
            if invoke(cli, endpoint).returncode == 0:
                raise RuntimeError("CLI reported an unavailable agent as connected")
            child.stderr.close()
            child = start(agent, cli, endpoint, environment)
            if docs is not None:
                interruption(cli, endpoint, state / "state.db", docs, started)
            if pair is not None:
                saved = invoke(cli, endpoint, ("pairs", "show", pair["id"]))
                if saved.returncode != 0 or json.loads(saved.stdout) != pair:
                    raise RuntimeError(f"Configuration did not survive agent crash: {saved}")
                remove_configuration(cli, endpoint, pair)

            # Two more unclean stops make three in a few minutes: the agent
            # starts in safe mode and syncs nothing until told to.
            for _ in range(2):
                child.kill()
                child.wait(timeout=COMMAND_SECONDS)
                child.stderr.close()
                child = start(agent, cli, endpoint, environment)
            paused = invoke(cli, endpoint)
            if "syncing paused after 3 unexpected stops" not in paused.stdout:
                raise RuntimeError(f"A crash loop did not start safe mode: {paused.stdout}")
            resumed = invoke(cli, endpoint, ("safe-mode", "off"))
            if arguments.configuration == "denied":
                # Resuming is private: a client the agent cannot verify is refused.
                if resumed.returncode == 0:
                    raise RuntimeError("An unverified client ended safe mode")
            elif resumed.returncode != 0 or "sync available" not in resumed.stdout:
                raise RuntimeError(f"Safe mode did not end: {resumed.stdout} {resumed.stderr}")
            child.terminate()
            if child.wait(timeout=COMMAND_SECONDS) != 0:
                raise RuntimeError("Agent did not shut down cleanly on SIGTERM")

            database = state / "state.db"
            unreadable_interruption(agent, endpoint, environment, database)
            with closing(sqlite3.connect(database)) as connection:
                version = connection.execute("PRAGMA user_version").fetchone()[0]
                connection.execute(f"PRAGMA user_version={version + 1}")
                connection.commit()
            before = database.read_bytes()
            incompatible = subprocess.run([str(agent), "--socket", str(endpoint)],
                                          env=environment, capture_output=True,
                                          text=True, timeout=COMMAND_SECONDS)
            if incompatible.returncode == 0 or "schema reader" not in incompatible.stderr:
                raise RuntimeError(f"Incompatible state was not refused: {incompatible.stderr}")
            if database.read_bytes() != before:
                raise RuntimeError("Incompatible-state refusal changed the database")
        except Exception as error:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=COMMAND_SECONDS)
            details = ""
            if child.stderr is not None and not child.stderr.closed:
                details = " | ".join(child.stderr.read().splitlines())
            raise RuntimeError(f"{error}; agent exit {child.returncode}; stderr: {details}") from error
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=COMMAND_SECONDS)
            if child.stderr is not None:
                child.stderr.close()
    print(f"Agent/CLI lifecycle, state, framing and configuration ({arguments.configuration}) passed")


if __name__ == "__main__":
    main()
