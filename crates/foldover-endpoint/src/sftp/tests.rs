//! Against OpenSSH's `sftp-server` on standard streams, like the driver's
//! tests. Skipped where the server is not installed.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use foldover_net::sftp::Session;
use foldover_types::{CaseMatching, Durability, NameMatching, PairOptions, UnicodeMatching};

use super::*;
use crate::{Endpoint, Expected, Filter, LocalEndpoint};

mod small_files;

fn server() -> Option<PathBuf> {
    std::env::var_os("FOLDOVER_SFTP_SERVER")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            [
                "/usr/libexec/sftp-server",
                "/usr/lib/openssh/sftp-server",
                "/usr/lib/ssh/sftp-server",
            ]
            .map(PathBuf::from),
        )
        .find(|path| path.exists())
}

/// An SFTP endpoint over a local `sftp-server`, rooted at `directory`.
fn remote(directory: &Path) -> Option<Endpoint> {
    let Some(server) = server() else {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return None;
    };
    let session = Session::spawn(&server, &[OsStr::new("-d"), OsStr::new("/")]).unwrap();
    let root = directory.as_os_str().as_encoded_bytes();
    Some(Endpoint::Sftp(
        SftpEndpoint::with_session(session, root).unwrap(),
    ))
}

/// A held SFTP endpoint over a local `sftp-server`, or `None` without one.
fn sftp(directory: &Path) -> Option<SftpEndpoint> {
    match remote(directory)? {
        Endpoint::Sftp(endpoint) => Some(endpoint),
        _ => unreachable!(),
    }
}

fn counted(directory: &Path, log: &Path) -> Option<SftpEndpoint> {
    let server = server()?;
    let relay = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../perf/sftp-relay.py");
    Some(
        SftpEndpoint::spawn(
            Path::new("python3"),
            &[
                OsStr::new("-u"),
                relay.as_os_str(),
                OsStr::new("--log"),
                log.as_os_str(),
                OsStr::new("--"),
                server.as_os_str(),
                // Make the server's creation defaults independent of the test runner.
                OsStr::new("-u"),
                OsStr::new("027"),
                OsStr::new("-d"),
                OsStr::new("/"),
            ],
            directory.as_os_str().as_encoded_bytes(),
        )
        .unwrap(),
    )
}

fn requests(log: &Path, kind: u64) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| {
            let event: serde_json::Value = serde_json::from_str(line).unwrap();
            event["event"] == "request" && event["kind"] == kind
        })
        .count()
}

#[test]
fn unchanged_staged_metadata_uses_one_stat() {
    use foldover_types::Propagation::Ignore;
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("packets");
    let Some(remote) = counted(directory.path(), &log) else {
        return;
    };
    fs::write(directory.path().join("staged"), b"bytes").unwrap();
    let mut session = remote.session();
    let stored = remote.remote(b"staged");
    let metadata = SftpEndpoint::foreign_metadata(&session.lstat(&stored).unwrap());
    let before = requests(&log, 7);
    let policy = MetadataPolicy::new(Ignore, Ignore, Ignore);
    remote
        .set_file_metadata_on(
            &mut session,
            &stored,
            Digest::from_bytes([0; 32]),
            metadata,
            policy,
        )
        .unwrap();
    assert_eq!(requests(&log, 7) - before, 1);
}

#[test]
fn archive_parent_reuse_keeps_component_checks_without_mkdir_refusals() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("packets");
    let Some(remote) = counted(directory.path(), &log) else {
        return;
    };
    let parent = b".foldover/archive/run/parent";
    remote.make_directories(parent, PRIVATE_DIRECTORY).unwrap();
    let before = requests(&log, 14); // SSH_FXP_MKDIR
    remote.make_directories(parent, PRIVATE_DIRECTORY).unwrap();
    assert_eq!(requests(&log, 14), before);
    // Reuse cannot turn an external substitution into a trusted directory.
    fs::remove_dir(directory.path().join(".foldover/archive/run/parent")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        outside.path(),
        directory.path().join(".foldover/archive/run/parent"),
    )
    .unwrap();
    assert!(
        remote
            .make_directories(b".foldover/archive/run/parent/child", PRIVATE_DIRECTORY)
            .is_err()
    );
    assert!(!outside.path().join("child").exists());
}

/// Some v3 servers report a missing path as generic FAILURE rather than
/// NO_SUCH_FILE. The stat-first optimization must still attempt creation.
#[test]
fn archive_parents_allow_generic_failure_for_missing_paths() {
    const GENERIC_MISSING: &str = r#"
import os, struct, subprocess, sys, threading
child = subprocess.Popen(sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
def requests():
    while chunk := os.read(0, 65536):
        child.stdin.write(chunk)
        child.stdin.flush()
    child.stdin.close()
threading.Thread(target=requests, daemon=True).start()
while head := child.stdout.read(4):
    length = struct.unpack(">I", head)[0]
    body = child.stdout.read(length)
    if body[0] == 101 and body[5:9] == struct.pack(">I", 2):
        body = body[:5] + struct.pack(">I", 4) + body[9:]
    sys.stdout.buffer.write(head + body)
    sys.stdout.buffer.flush()
child.wait()
"#;
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = proxy(directory.path(), GENERIC_MISSING, "generic missing status") else {
        return;
    };
    let missing = remote
        .session()
        .lstat(&remote.remote(b"missing"))
        .unwrap_err();
    assert_ne!(missing.kind(), io::ErrorKind::NotFound);
    remote
        .make_directories(b".foldover/archive/run/parent", PRIVATE_DIRECTORY)
        .unwrap();
    assert!(
        directory
            .path()
            .join(".foldover/archive/run/parent")
            .is_dir()
    );
}

#[test]
fn changed_staged_metadata_reads_back_the_final_state() {
    use foldover_types::Propagation::Sync;
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("packets");
    let Some(remote) = counted(directory.path(), &log) else {
        return;
    };
    fs::write(directory.path().join("staged"), b"bytes").unwrap();
    let stored = remote.remote(b"staged");
    let metadata = crate::ForeignMetadata {
        permissions: 0o750,
        modified: UNIX_EPOCH + Duration::from_secs(10),
    };
    let mut session = remote.session();
    let policy = MetadataPolicy::new(Sync, Sync, Sync);
    let before = requests(&log, 7);
    let digest = Digest::from_bytes([0; 32]);
    let version = remote
        .set_file_metadata_on(&mut session, &stored, digest, metadata, policy)
        .unwrap();
    assert_eq!(requests(&log, 7) - before, 2);
    assert_eq!(requests(&log, 9), 1); // SSH_FXP_SETSTAT
    assert_eq!(
        version,
        remote
            .staged_version_on(&mut session, &stored, digest, policy)
            .unwrap()
    );
}

/// The real `sftp-server` behind a filter that drops `fsync@openssh.com`
/// from the version handshake, so the session behaves like a server
/// without the extension while every other operation stays real.
const NO_FSYNC_PROXY: &str = r#"
import os, struct, subprocess, sys, threading

child = subprocess.Popen(
    sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE
)


def requests():
    while True:
        chunk = os.read(0, 65536)
        if not chunk:
            break
        child.stdin.write(chunk)
        child.stdin.flush()
    child.stdin.close()


threading.Thread(target=requests, daemon=True).start()

while True:
    head = child.stdout.read(4)
    if len(head) < 4:
        break
    (length,) = struct.unpack(">I", head)
    body = child.stdout.read(length)
    if len(body) < length:
        break
    if body[0] == 2 and len(body) >= 5:  # SSH_FXP_VERSION
        kept = b""
        rest = body[5:]
        while rest:
            (size,) = struct.unpack(">I", rest[:4])
            name = rest[4 : 4 + size]
            rest = rest[4 + size :]
            (size,) = struct.unpack(">I", rest[:4])
            data = rest[4 : 4 + size]
            rest = rest[4 + size :]
            if name != b"fsync@openssh.com":
                kept += struct.pack(">I", len(name)) + name
                kept += struct.pack(">I", len(data)) + data
        body = body[:5] + kept
        head = struct.pack(">I", len(body))
    sys.stdout.buffer.write(head + body)
    sys.stdout.buffer.flush()

child.wait()
"#;

/// A proxy for a server whose ordinary v3 rename replaces its target.
/// It rewrites `SSH_FXP_RENAME` to OpenSSH's atomic replacing extension.
const REPLACING_RENAME_PROXY: &str = r#"
import struct, subprocess, sys, threading, time

child = subprocess.Popen(
    sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE
)
closing = set()
closing_lock = threading.Lock()


def packet(stream):
    head = stream.read(4)
    if len(head) < 4:
        return None
    (length,) = struct.unpack(">I", head)
    body = stream.read(length)
    if len(body) < length:
        return None
    return body


def requests():
    while True:
        body = packet(sys.stdin.buffer)
        if body is None:
            break
        if body[0] == 18:  # SSH_FXP_RENAME
            extension = b"posix-rename@openssh.com"
            original = body
            body = bytes([200]) + body[1:5]
            body += struct.pack(">I", len(extension)) + extension
            body += original[5:]
        elif body[0] == 4:  # SSH_FXP_CLOSE
            with closing_lock:
                closing.add(struct.unpack(">I", body[1:5])[0])
        child.stdin.write(struct.pack(">I", len(body)) + body)
        child.stdin.flush()
    child.stdin.close()


threading.Thread(target=requests, daemon=True).start()

while True:
    body = packet(child.stdout)
    if body is None:
        break
    if body[0] == 101:  # SSH_FXP_STATUS
        request = struct.unpack(">I", body[1:5])[0]
        with closing_lock:
            delayed = request in closing
            closing.discard(request)
        if delayed:
            # Let tests replace a just-written path before its creator sees
            # CLOSE complete and verifies the final bytes.
            time.sleep(0.5)
    sys.stdout.buffer.write(struct.pack(">I", len(body)) + body)
    sys.stdout.buffer.flush()

child.wait()
"#;

/// A proxy that loses the answer to the first `SSH_FXP_RENAME`: the
/// request reaches the server and its answer comes back, but the proxy
/// forwards neither, so the client sees a connection closed mid-answer.
const LOST_RENAME_PROXY: &str = r#"
import os, struct, subprocess, sys, threading, time

child = subprocess.Popen(
    sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE
)

state = {"armed": False, "rename_id": None}
lock = threading.Lock()


def packet(stream):
    head = stream.read(4)
    if len(head) < 4:
        return None
    (length,) = struct.unpack(">I", head)
    body = stream.read(length)
    if len(body) < length:
        return None
    return head + body


def forward_input():
    while True:
        frame = packet(sys.stdin.buffer)
        if frame is None:
            break
        if frame[4] == 18 and len(frame) >= 9:  # SSH_FXP_RENAME
            with lock:
                state["armed"] = True
                state["rename_id"] = struct.unpack(">I", frame[5:9])[0]
        try:
            child.stdin.write(frame)
            child.stdin.flush()
        except (BrokenPipeError, OSError):
            break
    try:
        child.stdin.close()
    except OSError:
        pass


threading.Thread(target=forward_input, daemon=True).start()

while True:
    frame = packet(child.stdout)
    if frame is None:
        break
    with lock:
        armed = state["armed"]
        rename_id = state["rename_id"]
    if (
        armed
        and frame[4] == 101  # SSH_FXP_STATUS
        and len(frame) >= 9
        and struct.unpack(">I", frame[5:9])[0] == rename_id
    ):
        # The rename landed; its answer is what the client never sees.
        break
    sys.stdout.buffer.write(frame)
    sys.stdout.buffer.flush()

# Let the server settle, then close without forwarding the answer.
time.sleep(0.2)
child.terminate()
sys.exit(0)
"#;

/// A proxy that lists every root entry twice and fails the second listing
/// of `parent`, so the folder's children are hashed before its late listing
/// failure covers them. The final unavailable-prefix retain must drop them.
///
/// Every session is its own proxy process, and the walk's second listing
/// opens another session whenever a reader holds the first. The first
/// listing therefore leaves a mark on disk, at the path given before the
/// server's command, for whichever session is asked next.
const LATE_LISTING_PROXY: &str = r#"
import os, struct, subprocess, sys, threading

listed = sys.argv[1]
child = subprocess.Popen(sys.argv[2:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
lock = threading.Lock()
opened = {}
handles = {}
listing = {}
PARENT = b"/parent"


def late(path):
    if not path.endswith(PARENT):
        return False
    try:
        os.mkdir(listed)
    except FileExistsError:
        return True
    return False


def packet(stream):
    head = stream.read(4)
    if len(head) < 4:
        return None
    (length,) = struct.unpack(">I", head)
    body = stream.read(length)
    if len(body) < length:
        return None
    return head + body


def string(body, offset):
    (count,) = struct.unpack(">I", body[offset : offset + 4])
    return bytes(body[offset + 4 : offset + 4 + count]), offset + 4 + count


def requests():
    while True:
        frame = packet(sys.stdin.buffer)
        if frame is None:
            break
        body = frame[4:]
        kind = body[0]
        request = struct.unpack(">I", body[1:5])[0]
        if kind == 11:  # SSH_FXP_OPENDIR
            path, _ = string(body, 5)
            with lock:
                opened[request] = path
            if late(path):
                status = (
                    bytes([101])
                    + struct.pack(">I", request)
                    + struct.pack(">I", 4)
                    + struct.pack(">I", 4)
                    + b"late"
                    + struct.pack(">I", 0)
                )
                sys.stdout.buffer.write(struct.pack(">I", len(status)) + status)
                sys.stdout.buffer.flush()
                continue
        elif kind == 12:  # SSH_FXP_READDIR
            handle, _ = string(body, 5)
            with lock:
                path = handles.get(handle)
                if path is not None:
                    listing[request] = path
        child.stdin.write(frame)
        child.stdin.flush()
    child.stdin.close()


threading.Thread(target=requests, daemon=True).start()

while True:
    frame = packet(child.stdout)
    if frame is None:
        break
    body = frame[4:]
    kind = body[0]
    if kind == 102:  # SSH_FXP_HANDLE
        request = struct.unpack(">I", body[1:5])[0]
        handle, _ = string(body, 5)
        with lock:
            path = opened.pop(request, None)
            if path is not None:
                handles[handle] = path
    elif kind == 104:  # SSH_FXP_NAME
        request = struct.unpack(">I", body[1:5])[0]
        with lock:
            path = listing.get(request)
        if path is not None and not path.endswith(PARENT):
            (count,) = struct.unpack(">I", body[5:9])
            entries = body[9:]
            body = body[:5] + struct.pack(">I", count * 2) + entries + entries
            frame = struct.pack(">I", len(body)) + body
    sys.stdout.buffer.write(frame)
    sys.stdout.buffer.flush()

child.wait()
"#;

fn proxy(directory: &Path, script: &str, description: &str) -> Option<SftpEndpoint> {
    proxy_given(directory, script, &[], description)
}

/// `proxy`, handing the script `given` before the server's command.
fn proxy_given(
    directory: &Path,
    script: &str,
    given: &[&OsStr],
    description: &str,
) -> Option<SftpEndpoint> {
    let python = std::process::Command::new("python3")
        .arg("--version")
        .status()
        .ok()
        .filter(|status| status.success())
        .map(|_| PathBuf::from("python3"));
    let (Some(python), Some(server)) = (python, server()) else {
        eprintln!("python3 or sftp-server missing; {description} fixture skipped");
        return None;
    };
    let arguments: Vec<&OsStr> = [OsStr::new("-c"), OsStr::new(script)]
        .into_iter()
        .chain(given.iter().copied())
        .chain([server.as_os_str(), OsStr::new("-d"), OsStr::new("/")])
        .collect();
    let root = directory.as_os_str().as_encoded_bytes();
    Some(SftpEndpoint::spawn(&python, &arguments, root).unwrap())
}

/// An endpoint whose server speaks SFTP v3 but not the fsync extension,
/// or `None` without `python3` and an `sftp-server`.
fn without_fsync(directory: &Path) -> Option<SftpEndpoint> {
    proxy(directory, NO_FSYNC_PROXY, "no-fsync")
}

fn replacing_rename(directory: &Path) -> Option<SftpEndpoint> {
    proxy(directory, REPLACING_RENAME_PROXY, "replacing-rename")
}

fn lost_rename(directory: &Path) -> Option<SftpEndpoint> {
    proxy(directory, LOST_RENAME_PROXY, "lost-rename")
}

fn proceed() -> ScanControl {
    ScanControl::Continue
}

#[test]
fn cancelling_a_directory_listing_does_not_process_its_remaining_rows() {
    use std::cell::Cell;
    for parallel in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        for index in 0..32 {
            fs::create_dir(directory.path().join(format!("d-{index:03}"))).unwrap();
        }
        let log = tempfile::NamedTempFile::new().unwrap();
        let remote = if parallel {
            pooled(directory.path(), log.path())
        } else {
            sftp(directory.path())
        };
        let Some(remote) = remote else { return };
        let listed = Cell::new(0);
        let result = remote.observe_reporting(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut || {
                if listed.get() == 0 {
                    ScanControl::Continue
                } else {
                    ScanControl::Cancel
                }
            },
            &mut |step| {
                if step == ObserveStep::Listed {
                    listed.set(listed.get() + 1);
                }
            },
        );
        assert!(matches!(result, Err(ScanError::Cancelled)));
        assert_eq!(
            listed.get(),
            1,
            "directory rows must honor the caller's stop"
        );
    }
}

#[test]
fn owned_observations_preserve_exact_cache_values_and_report_real_changes() {
    for parallel in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("folder")).unwrap();
        for index in 0..40 {
            fs::write(
                directory.path().join(format!("folder/{index:03}")),
                b"content",
            )
            .unwrap();
        }
        let log = tempfile::NamedTempFile::new().unwrap();
        let remote = if parallel {
            pooled(directory.path(), log.path())
        } else {
            sftp(directory.path())
        };
        let Some(remote) = remote else { return };
        let policy = PairOptions::default().metadata();
        let previous = remote
            .observe_from(policy, &Filter::none(), &BTreeMap::new(), &mut proceed)
            .unwrap()
            .into_snapshot();
        let expected = previous.clone();
        let mut observed = remote
            .observe_owned(
                policy,
                &Filter::none(),
                previous,
                Arc::new(foldover_types::PathMap::new()),
                foldover_types::Side::Right,
                crate::ObservationHints::default(),
                StatTrust::Read,
                &mut proceed,
                &mut |_| {},
            )
            .unwrap();
        assert!(observed.snapshot_entries().eq(expected.iter()));
        assert_eq!(observed.finish_snapshot(), Some(false));

        fs::write(directory.path().join("folder/000"), b"changed").unwrap();
        fs::remove_file(directory.path().join("folder/001")).unwrap();
        let previous = observed.into_snapshot();
        let borrowed = remote
            .observe_from(policy, &Filter::none(), &previous, &mut proceed)
            .unwrap();
        let mut owned = remote
            .observe_owned(
                policy,
                &Filter::none(),
                previous,
                Arc::new(foldover_types::PathMap::new()),
                foldover_types::Side::Right,
                crate::ObservationHints::default(),
                StatTrust::Read,
                &mut proceed,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(owned.versions(), borrowed.versions());
        assert_eq!(owned.finish_snapshot(), Some(true));
        assert!(!owned.entries().contains_key(&path(b"folder/001")));
    }
}

fn path(bytes: &[u8]) -> SyncPath {
    SyncPath::try_from(bytes).unwrap()
}

#[test]
fn roots_relate_only_on_one_server_and_hosts_fold_case() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("inner")).unwrap();
    let Some(mut outer) = sftp(directory.path()) else {
        return;
    };
    let Some(mut inner) = sftp(&directory.path().join("inner")) else {
        return;
    };
    // `open` stores `host:port` as the locator spelled it; DNS names are
    // case-insensitive, so `NAS` and `nas` are the same server.
    outer.server = Some("NAS:22".into());
    inner.server = Some("nas:22".into());
    assert_eq!(outer.relation_to(&inner), crate::RootRelation::Contains);
    assert_eq!(inner.relation_to(&outer), crate::RootRelation::Within);
    assert_eq!(inner.relation_to(&inner), crate::RootRelation::Same);

    // Another port or an unknown server never overlaps.
    inner.server = Some("nas:2222".into());
    assert_eq!(outer.relation_to(&inner), crate::RootRelation::Disjoint);
    inner.server = None;
    assert_eq!(outer.relation_to(&inner), crate::RootRelation::Disjoint);
    inner.server = Some("nas:22".into());
    outer.server = Some("other:22".into());
    assert_eq!(outer.relation_to(&inner), crate::RootRelation::Disjoint);

    // Synthetic locators test raw comparison on case-insensitive hosts too.
    outer.server = Some("nas:22".into());
    outer.root.extend_from_slice(b"/Inner");
    assert_eq!(inner.relation_to(&outer), crate::RootRelation::Disjoint);
}

#[test]
fn archived_runs_are_only_directories_named_like_runs() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let archive = directory.path().join(".foldover/archive");
    let run = crate::local::archive::archive_name(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    let pair: foldover_types::PairId = "0123456789abcdef0123456789abcdef".parse().unwrap();
    let tied =
        crate::local::archive::run_name(UNIX_EPOCH + Duration::from_secs(1_700_000_000), pair);
    let tied_first = format!("{tied}_00000000000000000000000000000001");
    let tied_second = format!("{tied}_00000000000000000000000000000002");
    let file = crate::local::archive::archive_name(UNIX_EPOCH + Duration::from_secs(1_700_000_001));
    let link = crate::local::archive::archive_name(UNIX_EPOCH + Duration::from_secs(1_700_000_002));
    fs::create_dir_all(archive.join(&run)).unwrap();
    fs::create_dir_all(archive.join(&tied_first)).unwrap();
    fs::create_dir_all(archive.join(&tied_second)).unwrap();
    fs::write(archive.join(&file), b"not a run").unwrap();
    std::os::unix::fs::symlink(&run, archive.join(&link)).unwrap();
    fs::create_dir(archive.join("kept by the user")).unwrap();

    let runs: Vec<String> = remote
        .archived_runs()
        .unwrap()
        .iter()
        .map(|run| run.name().to_owned())
        .collect();
    assert_eq!(runs, [tied_second, tied_first, run]);
}

/// The walk streams checks as it lists, so a nested tree of more than the
/// reader queue is not fully listed before its first check lands. A
/// whole-tree inventory checked only after listing every entry.
#[test]
fn checks_land_while_a_nested_tree_is_still_being_listed() {
    const FOLDERS: usize = 8;
    const FILES_PER_FOLDER: usize = 4;
    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(remote) = pooled(directory.path(), &logs.path().join("sessions")) else {
        return;
    };
    for folder in 0..FOLDERS {
        let folder = directory.path().join(format!("folder-{folder}"));
        fs::create_dir(&folder).unwrap();
        for file in 0..FILES_PER_FOLDER {
            fs::write(folder.join(format!("{file}.txt")), b"payload").unwrap();
        }
    }
    let total = FOLDERS * (FILES_PER_FOLDER + 1);
    let mut listed = 0;
    let mut checked = 0;
    let mut first_checked = None;
    let observation = remote
        .observe_reporting(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |step| match step {
                ObserveStep::Listed => listed += 1,
                ObserveStep::Checked => {
                    checked += 1;
                    first_checked.get_or_insert(listed);
                }
            },
        )
        .unwrap();
    assert_eq!(listed, total);
    assert_eq!(checked, total);
    assert_eq!(observation.entries().len(), total);
    let first_checked = first_checked.expect("every entry is checked");
    assert!(
        first_checked <= 2 * PARALLEL_READS.get() + 1,
        "the first check landed at {first_checked}, past the reader queue"
    );
    assert!(
        first_checked < total,
        "the first check landed at {first_checked}, after the whole walk"
    );
}

/// A folder listed once to hash its children and listed again to failure
/// covers those children: the final unavailable-prefix retain drops them,
/// as the streamed local walk does.
#[test]
fn a_late_parent_listing_failure_suppresses_its_hashed_children() {
    let (directory, sessions) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::create_dir(directory.path().join("parent")).unwrap();
    fs::write(directory.path().join("parent/child"), b"payload").unwrap();
    fs::write(directory.path().join("parent/.foldover-tmp-copy"), b"keep").unwrap();
    fs::write(directory.path().join(".foldover-tmp-safe"), b"recover").unwrap();
    let listed = sessions.path().join("listed");
    let Some(remote) = proxy_given(
        directory.path(),
        LATE_LISTING_PROXY,
        &[listed.as_os_str()],
        "late listing",
    ) else {
        return;
    };
    let observed = remote
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    assert!(observed.leftovers().contains(&path(b".foldover-tmp-safe")));
    assert!(
        !observed
            .leftovers()
            .contains(&path(b"parent/.foldover-tmp-copy"))
    );
    assert_eq!(observed.unavailable(), &[path(b"parent")]);
    assert!(!observed.entries().contains_key(&path(b"parent")));
    assert!(!observed.entries().contains_key(&path(b"parent/child")));
}

/// Workers only capture versions; the caller's control and progress run on
/// the walk's thread, so a cancellation or a progress callback cannot race
/// the observation it describes.
#[test]
fn control_and_progress_stay_on_the_run_thread() {
    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(remote) = pooled(directory.path(), &logs.path().join("sessions")) else {
        return;
    };
    for index in 0..8 {
        fs::write(directory.path().join(format!("file-{index}")), b"payload").unwrap();
    }
    let caller = std::thread::current().id();
    let mut control_thread = None;
    let mut progress_thread = None;
    let observation = remote
        .observe_reporting(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut || {
                control_thread.get_or_insert(std::thread::current().id());
                ScanControl::Continue
            },
            &mut |_| {
                progress_thread.get_or_insert(std::thread::current().id());
            },
        )
        .unwrap();
    assert_eq!(observation.entries().len(), 8);
    assert_eq!(control_thread, Some(caller));
    assert_eq!(progress_thread, Some(caller));
}

/// A cancellation callback that returns Cancel once and then Continue must
/// still stop the readers: the shared stop is terminal, and the failed call
/// publishes nothing.
#[test]
fn a_one_shot_cancellation_is_terminal() {
    const FILES: usize = 64;
    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(remote) = pooled(directory.path(), &logs.path().join("sessions")) else {
        return;
    };
    for file in 0..FILES {
        fs::write(directory.path().join(format!("{file}.txt")), b"payload").unwrap();
    }
    let mut calls = 0;
    let result = remote.observe_from(
        PairOptions::default().metadata(),
        &Filter::none(),
        &BTreeMap::new(),
        &mut || {
            calls += 1;
            if calls == 5 {
                ScanControl::Cancel
            } else {
                ScanControl::Continue
            }
        },
    );
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");
    assert!(calls >= 5);

    let observed = remote
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    assert_eq!(observed.entries().len(), FILES);
}

/// Cancelling stops the readers and winds them down; the failed call
/// publishes no partial observation, and the endpoint observes again.
#[test]
fn cancelling_an_overlapped_observation_leaves_no_partial_result() {
    const FILES: usize = 64;
    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(remote) = pooled(directory.path(), &logs.path().join("sessions")) else {
        return;
    };
    for file in 0..FILES {
        fs::write(directory.path().join(format!("{file}.txt")), b"payload").unwrap();
    }
    let checked = std::cell::Cell::new(0);
    let result = remote.observe_reporting(
        PairOptions::default().metadata(),
        &Filter::none(),
        &BTreeMap::new(),
        &mut || match checked.get() {
            0 => ScanControl::Continue,
            _ => ScanControl::Cancel,
        },
        &mut |step| {
            if step == ObserveStep::Checked {
                checked.set(checked.get() + 1);
            }
        },
    );
    assert!(matches!(result, Err(ScanError::Cancelled)), "{result:?}");

    let observation = remote
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    assert_eq!(observation.entries().len(), FILES);
}

/// An endpoint that can open more sessions, each started through a shell
/// that appends a line to `log`, or `None` without a server.
fn pooled(directory: &Path, log: &Path) -> Option<SftpEndpoint> {
    let Some(server) = server() else {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return None;
    };
    let script = format!(
        "echo session >> '{}'; exec '{}' -d /",
        log.display(),
        server.display()
    );
    let endpoint = SftpEndpoint::spawn(
        Path::new("/bin/sh"),
        &[OsStr::new("-c"), OsStr::new(&script)],
        directory.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    Some(endpoint)
}

/// PLAN.md §4.9: reading a folder's files uses several sessions, and finds
/// exactly what one session finds, down to what it could not read.
#[test]
fn several_sessions_observe_what_one_session_does() {
    use std::os::unix::fs::PermissionsExt;

    const FOLDERS: usize = 8;
    const FILES_PER_FOLDER: usize = 25;

    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let log = logs.path().join("sessions");
    let Some(pooled) = pooled(directory.path(), &log) else {
        return;
    };
    let single = sftp(directory.path()).unwrap();
    assert_eq!(pooled.workers().get(), 4);
    assert_eq!(single.workers().get(), 1);

    for folder in 0..FOLDERS {
        let folder = directory.path().join(format!("folder-{folder}"));
        fs::create_dir(&folder).unwrap();
        for file in 0..FILES_PER_FOLDER {
            let name = folder.join(format!("{file}.txt"));
            fs::write(name, format!("{} {file}", folder.display())).unwrap();
        }
    }
    std::os::unix::fs::symlink("folder-0", directory.path().join("link")).unwrap();
    let (locked, sealed) = (
        directory.path().join("folder-1/locked"),
        directory.path().join("sealed"),
    );
    fs::write(&locked, b"secret").unwrap();
    fs::create_dir(&sealed).unwrap();
    fs::write(sealed.join("inside"), b"secret").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o0)).unwrap();

    let observe = |endpoint: &SftpEndpoint| {
        let mut steps = Vec::new();
        let observation = endpoint
            .observe_reporting(
                PairOptions::default().metadata(),
                &Filter::none(),
                &BTreeMap::new(),
                &mut proceed,
                &mut |step| steps.push(step),
            )
            .unwrap();
        (observation, steps)
    };
    let (one, one_steps) = observe(&single);
    let (several, several_steps) = observe(&pooled);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o700)).unwrap();

    let versions = |observation: &Observation| -> Vec<_> {
        let entries = observation.entries().iter();
        entries
            .map(|(path, entry)| (path.clone(), entry.version()))
            .collect()
    };
    let unread = |observation: &Observation| -> Vec<_> {
        let issues = observation.issues().iter();
        issues.map(|issue| issue.path().clone()).collect()
    };
    assert_eq!(versions(&several), versions(&one));
    assert_eq!(unread(&several), unread(&one));
    assert_eq!(
        unread(&several),
        [path(b"folder-1/locked"), path(b"sealed")]
    );

    let count = |steps: &[ObserveStep], wanted: ObserveStep| {
        steps.iter().filter(|&&step| step == wanted).count()
    };
    assert_eq!(
        count(&several_steps, ObserveStep::Checked),
        count(&one_steps, ObserveStep::Checked)
    );
    assert_eq!(
        count(&several_steps, ObserveStep::Listed),
        count(&several_steps, ObserveStep::Checked)
    );

    let sessions = fs::read_to_string(&log).unwrap().lines().count();
    assert!(sessions > 1, "observed on {sessions} session");
}

#[test]
fn cancelling_stops_an_observation_on_several_sessions() {
    const FILES: usize = 64;

    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(pooled) = pooled(directory.path(), &logs.path().join("sessions")) else {
        return;
    };
    for file in 0..FILES {
        fs::write(directory.path().join(format!("{file}.txt")), b"data").unwrap();
    }

    // The first call lets the root be listed; the next stops the reads.
    let mut calls = 0;
    let observed = pooled.observe_from(
        PairOptions::default().metadata(),
        &Filter::none(),
        &BTreeMap::new(),
        &mut || {
            calls += 1;
            if calls > 1 {
                ScanControl::Cancel
            } else {
                ScanControl::Continue
            }
        },
    );
    assert!(
        matches!(observed, Err(ScanError::Cancelled)),
        "{observed:?}"
    );

    // The sessions came back: the same endpoint observes again.
    let observed = pooled.observe_from(
        PairOptions::default().metadata(),
        &Filter::none(),
        &BTreeMap::new(),
        &mut proceed,
    );
    assert_eq!(observed.unwrap().entries().len(), FILES);
}

#[test]
fn cancelling_a_mutation_stops_while_every_session_is_busy() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let Some(mut remote) = sftp(directory.path()) else {
        return;
    };
    let file = directory.path().join("victim");
    fs::write(&file, b"keep me").unwrap();
    let options = PairOptions::default();
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    let name = path(b"victim");
    let current = observed.entries()[&name].clone();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options);

    let (attempted, reconnecting) = mpsc::channel();
    remote.connect = Some(std::sync::Arc::new(move || {
        let _ = attempted.send(());
        Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "server unavailable",
        ))
    }));
    let held = remote.session();
    let stopped = Arc::new(AtomicBool::new(false));

    let result = std::thread::scope(|scope| {
        let stopping = Arc::clone(&stopped);
        let (finished, answer) = mpsc::sync_channel(1);
        let (endpoint, victim, expected, scope_run) = (&remote, &name, &current, &run);
        let worker = scope.spawn(move || {
            let result = endpoint.remove(victim, expected, scope_run, &mut || {
                if stopping.load(Ordering::SeqCst) {
                    ScanControl::Cancel
                } else {
                    ScanControl::Continue
                }
            });
            let _ = finished.send(result);
        });

        reconnecting
            .recv_timeout(Duration::from_secs(3))
            .expect("the mutation never waited for a session");
        stopped.store(true, Ordering::SeqCst);
        let result = answer.recv_timeout(Duration::from_secs(3));
        drop(held);
        if result.is_err() {
            let _ = answer.recv_timeout(Duration::from_secs(3));
        }
        worker.join().unwrap();
        result.expect("cancellation did not interrupt the session wait")
    });

    assert!(
        matches!(result, Err(ApplyError::Scan(ScanError::Cancelled))),
        "{result:?}"
    );
    assert_eq!(fs::read(file).unwrap(), b"keep me");
}

#[test]
fn cancelling_archive_pruning_stops_while_every_session_is_busy() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};

    let directory = tempfile::tempdir().unwrap();
    let archive = directory
        .path()
        .join(".foldover/archive/1970-01-01T00-00-00.000Z");
    fs::create_dir_all(&archive).unwrap();
    fs::write(archive.join("kept"), b"keep me").unwrap();
    let Some(mut remote) = sftp(directory.path()) else {
        return;
    };

    let (attempted, reconnecting) = mpsc::channel();
    remote.connect = Some(std::sync::Arc::new(move || {
        let _ = attempted.send(());
        Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "server unavailable",
        ))
    }));
    let held = remote.session();
    let stopped = Arc::new(AtomicBool::new(false));

    let result = std::thread::scope(|scope| {
        let stopping = Arc::clone(&stopped);
        let (finished, answer) = mpsc::sync_channel(1);
        let endpoint = &remote;
        let worker = scope.spawn(move || {
            let result = endpoint.prune_archive(
                Duration::from_secs(1),
                UNIX_EPOCH + Duration::from_secs(2),
                crate::Pruning::Everyone,
                &mut || {
                    if stopping.load(Ordering::SeqCst) {
                        ScanControl::Cancel
                    } else {
                        ScanControl::Continue
                    }
                },
            );
            let _ = finished.send(result);
        });

        reconnecting
            .recv_timeout(Duration::from_secs(3))
            .expect("archive pruning never waited for a session");
        stopped.store(true, Ordering::SeqCst);
        let result = answer.recv_timeout(Duration::from_secs(3));
        drop(held);
        if result.is_err() {
            let _ = answer.recv_timeout(Duration::from_secs(3));
        }
        worker.join().unwrap();
        result.expect("cancellation did not interrupt archive pruning")
    });

    assert!(
        matches!(result, Err(ApplyError::Scan(ScanError::Cancelled))),
        "{result:?}"
    );
    assert_eq!(fs::read(archive.join("kept")).unwrap(), b"keep me");
}

/// Storing a snapshot writes only what differs, so an entry read again and
/// found the same must keep its exact stored observation.
#[test]
fn an_entry_read_unchanged_keeps_its_stored_observation() {
    // A stored fingerprint starts with when it was observed.
    const OBSERVED_AT_BYTES: usize = 8 + 4;

    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let (kept, edited, retouched) = (
        directory.path().join("kept"),
        directory.path().join("edited"),
        directory.path().join("retouched"),
    );
    fs::write(&kept, b"same").unwrap();
    fs::write(&edited, b"before").unwrap();
    fs::write(&retouched, b"before").unwrap();
    fs::create_dir(directory.path().join("folder")).unwrap();

    let policy = PairOptions::default().metadata();
    let observe = |previous: &BTreeMap<SyncPath, ObservedEntry>| {
        remote
            .observe_from(policy, &Filter::none(), previous, &mut proceed)
            .unwrap()
            .entries()
            .clone()
    };
    let first = observe(&BTreeMap::new());

    // Observed long ago, so a rewritten fingerprint would show.
    let aged: BTreeMap<_, _> = first
        .iter()
        .map(|(path, entry)| {
            let mut fingerprint = entry.fingerprint_bytes();
            fingerprint[..OBSERVED_AT_BYTES].fill(0);
            let entry = ObservedEntry::restore(entry.version(), &fingerprint).unwrap();
            (path.clone(), entry)
        })
        .collect();

    // Other bytes of the same length under the same stat: only reading tells.
    let stat = fs::metadata(&edited).unwrap();
    fs::write(&edited, b"after!").unwrap();
    fs::File::options()
        .write(true)
        .open(&edited)
        .unwrap()
        .set_modified(stat.modified().unwrap())
        .unwrap();
    // The same bytes under a new stat.
    fs::File::options()
        .write(true)
        .open(&retouched)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000))
        .unwrap();
    let second = observe(&aged);

    assert_eq!(second[&path(b"kept")], aged[&path(b"kept")]);
    assert_eq!(second[&path(b"folder")], aged[&path(b"folder")]);
    assert_ne!(
        second[&path(b"edited")].version(),
        first[&path(b"edited")].version()
    );
    assert_ne!(
        second[&path(b"edited")].fingerprint_bytes(),
        aged[&path(b"edited")].fingerprint_bytes()
    );
    assert_ne!(
        second[&path(b"retouched")].fingerprint_bytes(),
        aged[&path(b"retouched")].fingerprint_bytes()
    );
}

#[test]
fn unreadable_directories_still_complete_scan_progress() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let private = directory.path().join("private");
    fs::create_dir(&private).unwrap();
    fs::write(directory.path().join("safe"), b"copy me").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o0)).unwrap();
    let mut steps = Vec::new();
    let result = remote.observe_reporting(
        PairOptions::default().metadata(),
        &Filter::none(),
        &std::collections::BTreeMap::new(),
        &mut proceed,
        &mut |step| steps.push(step),
    );
    fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(result.unwrap().issues().len(), 1);
    let listed = steps
        .iter()
        .filter(|&&step| step == ObserveStep::Listed)
        .count();
    let checked = steps
        .iter()
        .filter(|&&step| step == ObserveStep::Checked)
        .count();
    assert_eq!((listed, checked), (2, 2));
}

#[test]
fn oversized_sidecars_are_excluded_before_classification() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let filter = Filter::none().with_size_limit(Some(8));
    let options = PairOptions::default();
    fs::write(directory.path().join("._heavy"), vec![0; 100]).unwrap();
    fs::write(directory.path().join("plain"), b"content").unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &filter,
            &std::collections::BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    assert_eq!(observed.oversized(), &[path(b"._heavy")]);
    assert!(observed.entries().contains_key(&path(b"plain")));

    // An ambiguous sidecar is reported without hiding healthy files.
    fs::write(directory.path().join("._tiny"), b"1234").unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &filter,
            &std::collections::BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    assert!(observed.entries().contains_key(&path(b"plain")));
    assert_eq!(observed.unavailable(), &[path(b"._tiny")]);
    assert_eq!(observed.issues()[0].path(), &path(b"._tiny"));
}

/// An unavailable folder covers its own path and descendants, never a
/// sibling whose name shares its bytes.
#[test]
fn unavailable_directories_suppress_only_their_own_subtrees() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let private = directory.path().join("d");
    fs::create_dir(&private).unwrap();
    fs::write(private.join("child"), b"hidden").unwrap();
    for name in ["d-b", "d.txt", "d0"] {
        let folder = directory.path().join(name);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("keep"), b"keep").unwrap();
    }
    fs::set_permissions(&private, fs::Permissions::from_mode(0o0)).unwrap();
    let observed = remote
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(observed.unavailable(), &[path(b"d")]);
    assert!(!observed.entries().contains_key(&path(b"d")));
    assert!(!observed.entries().contains_key(&path(b"d/child")));
    for name in [b"d-b/keep".as_slice(), b"d.txt/keep", b"d0/keep"] {
        assert!(observed.entries().contains_key(&path(name)), "{name:?}");
    }
}

/// A file that cannot be read suppresses its own path, not names that
/// merely start with the same bytes.
#[test]
fn unavailable_files_suppress_only_their_own_path() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let unreadable = directory.path().join("f");
    fs::write(&unreadable, b"hidden").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o0)).unwrap();
    for name in ["f-b", "f.txt", "f0"] {
        let folder = directory.path().join(name);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("keep"), b"keep").unwrap();
    }
    let observed = remote
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(observed.unavailable(), &[path(b"f")]);
    assert!(!observed.entries().contains_key(&path(b"f")));
    for name in [b"f-b/keep".as_slice(), b"f.txt/keep", b"f0/keep"] {
        assert!(observed.entries().contains_key(&path(name)), "{name:?}");
    }
}

#[test]
fn unchanged_sftp_attributes_cannot_hide_a_content_change() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("note");
    let settled = UNIX_EPOCH + Duration::from_secs(1);
    let set_time = || {
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(settled))
            .unwrap();
    };
    fs::write(&file, b"before").unwrap();
    set_time();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let options = PairOptions::default();
    let first = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    let before = remote.session().lstat(&remote.remote(b"note")).unwrap();

    // Preserving size and mtime is normal for remote copy/edit tools.
    fs::write(&file, b"after!").unwrap();
    set_time();
    let after = remote.session().lstat(&remote.remote(b"note")).unwrap();
    assert_eq!(stat_key(&before), stat_key(&after));
    let second = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            first.entries(),
            &mut proceed,
        )
        .unwrap();
    let key = path(b"note");
    assert_ne!(
        first.versions()[&key].content(),
        second.versions()[&key].content()
    );
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options);
    assert!(matches!(
        remote.remove(&key, &first.entries()[&key], &run, &mut proceed),
        Err(ApplyError::DestinationChanged(_))
    ));
    assert_eq!(fs::read(&file).unwrap(), b"after!");
    assert!(!directory.path().join(".foldover/archive").exists());
}

#[test]
fn reads_stop_at_the_observed_length_and_refuse_a_changed_file() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let name = path(b"data");

    // A file that grew since its stat streams nothing past it.
    fs::write(directory.path().join("data"), vec![3; 100]).unwrap();
    let before = remote.attributes(&name).unwrap().unwrap();
    fs::write(directory.path().join("data"), vec![9; 250]).unwrap();
    let mut received = Vec::new();
    let read = remote.read_file(&name, &before, &mut proceed, &mut |chunk| {
        received.extend_from_slice(chunk);
        Ok(())
    });
    assert!(matches!(read, Err(ScanError::Changed(_))), "{read:?}");
    assert!(
        received.len() <= 100,
        "the sink saw {} bytes",
        received.len()
    );

    // A file that shrank does not pass as its old stat either.
    fs::write(directory.path().join("data"), vec![3; 100]).unwrap();
    let before = remote.attributes(&name).unwrap().unwrap();
    fs::write(directory.path().join("data"), vec![3; 40]).unwrap();
    let read = remote.read_file(&name, &before, &mut proceed, &mut |_| Ok(()));
    assert!(matches!(read, Err(ScanError::Changed(_))), "{read:?}");
}

#[test]
fn bounded_control_reads_reject_overflow_instead_of_truncating() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let stored = remote.remote(b"control");
    for data in [b"".as_slice(), b"a", b"four"] {
        fs::write(directory.path().join("control"), data).unwrap();
        assert_eq!(
            read_small_on(&mut remote.session(), &stored, 4).unwrap(),
            Some(data.to_vec())
        );
    }
    fs::write(directory.path().join("control"), b"four!").unwrap();
    assert_eq!(
        read_small_on(&mut remote.session(), &stored, 4)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    // Overflow drains the wire, so the next control read still works.
    fs::write(directory.path().join("control"), b"ok").unwrap();
    assert_eq!(
        read_small_on(&mut remote.session(), &stored, 4).unwrap(),
        Some(b"ok".to_vec())
    );
}

#[test]
fn keep_copy_streams_a_file_beside_the_original_and_cancels_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let options = PairOptions::default();
    let data: Vec<u8> = (0..200_000).map(|index| index as u8).collect();
    fs::write(directory.path().join("report.bin"), &data).unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    let name = path(b"report.bin");
    let version = observed.entries()[&name].version();

    let copy = remote
        .keep_copy(&name, version, "Folder B", &options, &mut proceed)
        .unwrap();
    let copied = directory
        .path()
        .join(std::str::from_utf8(copy.as_bytes()).unwrap());
    assert_eq!(fs::read(&copied).unwrap(), data);
    assert_eq!(fs::read(directory.path().join("report.bin")).unwrap(), data);

    // A second copy takes the next free name.
    let second = remote
        .keep_copy(&name, version, "Folder B", &options, &mut proceed)
        .unwrap();
    assert!(second.as_bytes().ends_with(b" 2).bin"), "{second:?}");

    // Cancelling mid-copy removes the staged temporary. The version
    // check reads the file once first, so the control is polled about
    // seven times before the copy's own chunks arrive.
    let mut calls = 0;
    let cancelled = remote.keep_copy(&name, version, "Folder B", &options, &mut || {
        calls += 1;
        if calls > 9 {
            ScanControl::Cancel
        } else {
            ScanControl::Continue
        }
    });
    assert!(
        matches!(cancelled, Err(ApplyError::Scan(ScanError::Cancelled))),
        "{cancelled:?}"
    );
    let left: Vec<_> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".foldover-tmp-"))
        .collect();
    assert_eq!(left, Vec::<String>::new());

    // A file that no longer matches the version is not copied.
    fs::write(directory.path().join("report.bin"), b"changed").unwrap();
    assert!(matches!(
        remote.keep_copy(&name, version, "Folder B", &options, &mut proceed),
        Err(ApplyError::SourceChanged(_))
    ));
}

/// PLAN.md §4.9: copies from several threads go out on several sessions
/// at once and come back the same way, each file whole.
#[test]
fn copies_from_several_threads_use_their_own_sessions() {
    const FILES: usize = 32;
    let Some(server) = server() else {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    };
    let (local_directory, back_directory) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let remote_directory = tempfile::tempdir().unwrap();
    let remote = Endpoint::Sftp(
        SftpEndpoint::spawn(
            &server,
            &[OsStr::new("-d"), OsStr::new("/")],
            remote_directory.path().as_os_str().as_encoded_bytes(),
        )
        .unwrap(),
    );
    assert_eq!(remote.workers().get(), 4);
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    let back = Endpoint::Local(LocalEndpoint::open(back_directory.path()).unwrap());
    let options = PairOptions::default();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options.clone());
    let content = |index: usize| format!("file {index} ").repeat(4_000).into_bytes();
    for index in 0..FILES {
        fs::write(
            local_directory.path().join(format!("{index}.txt")),
            content(index),
        )
        .unwrap();
    }
    let observe = |endpoint: &Endpoint| {
        endpoint
            .observe_from(
                options.metadata(),
                &Filter::none(),
                &std::collections::BTreeMap::new(),
                &mut proceed,
                &mut |_| {},
            )
            .unwrap()
    };
    let copy_all = |to: &Endpoint, from: &Endpoint| {
        let observed = observe(from);
        let names: Vec<_> = observed.entries().keys().cloned().collect();
        std::thread::scope(|threads| {
            for share in names.chunks(FILES / 4) {
                let (observed, run) = (&observed, &run);
                threads.spawn(move || {
                    for name in share {
                        to.copy_from(
                            from,
                            name,
                            &observed.entries()[name],
                            Expected::Absent,
                            run,
                            &mut proceed,
                        )
                        .unwrap();
                    }
                });
            }
        });
    };

    copy_all(&remote, &local);
    copy_all(&back, &remote);
    for index in 0..FILES {
        let name = format!("{index}.txt");
        assert_eq!(
            fs::read(remote_directory.path().join(&name)).unwrap(),
            content(index)
        );
        assert_eq!(
            fs::read(back_directory.path().join(&name)).unwrap(),
            content(index)
        );
    }
}

#[test]
fn copies_both_ways_keep_content_and_archive_what_they_replace() {
    let local_directory = tempfile::tempdir().unwrap();
    let remote_directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(remote_directory.path()) else {
        return;
    };
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    let options = PairOptions::default();
    let policy = options.metadata();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options.clone());

    fs::create_dir(local_directory.path().join("docs")).unwrap();
    fs::write(local_directory.path().join("docs/a.txt"), b"local data").unwrap();
    std::os::unix::fs::symlink("a.txt", local_directory.path().join("docs/link")).unwrap();
    fs::write(
        remote_directory.path().join("from-server"),
        vec![7; 200_000],
    )
    .unwrap();

    let observe = |endpoint: &Endpoint| {
        endpoint
            .observe_from(
                policy,
                &Filter::none(),
                &std::collections::BTreeMap::new(),
                &mut proceed,
                &mut |_| {},
            )
            .unwrap()
    };
    let here = observe(&local);
    let there = observe(&remote);
    assert_eq!(
        there.entries().keys().collect::<Vec<_>>(),
        [&path(b"from-server")]
    );

    // Local to server: a folder, a file and a link.
    for name in [b"docs".as_slice(), b"docs/a.txt", b"docs/link"] {
        let name = path(name);
        let stored = remote
            .copy_from(
                &local,
                &name,
                &here.entries()[&name],
                Expected::Absent,
                &run,
                &mut proceed,
            )
            .unwrap();
        assert_eq!(stored.content(), here.entries()[&name].version().content());
    }
    assert_eq!(
        fs::read(remote_directory.path().join("docs/a.txt")).unwrap(),
        b"local data"
    );
    assert_eq!(
        fs::read_link(remote_directory.path().join("docs/link")).unwrap(),
        PathBuf::from("a.txt")
    );

    // Server to local.
    let name = path(b"from-server");
    local
        .copy_from(
            &remote,
            &name,
            &there.entries()[&name],
            Expected::Absent,
            &run,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(
        fs::read(local_directory.path().join("from-server")).unwrap(),
        vec![7; 200_000]
    );

    // A replacement on the server archives the previous version there.
    fs::write(local_directory.path().join("docs/a.txt"), b"newer").unwrap();
    let here = observe(&local);
    let there = observe(&remote);
    let name = path(b"docs/a.txt");
    remote
        .copy_from(
            &local,
            &name,
            &here.entries()[&name],
            Expected::Present(&there.entries()[&name]),
            &run,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(
        fs::read(remote_directory.path().join("docs/a.txt")).unwrap(),
        b"newer"
    );
    let archived = remote_directory
        .path()
        .join(".foldover/archive")
        .join(run.name())
        .join("docs/a.txt");
    assert_eq!(fs::read(archived).unwrap(), b"local data");

    // A file that changed since the plan is not overwritten.
    fs::write(
        remote_directory.path().join("docs/a.txt"),
        b"edited meanwhile",
    )
    .unwrap();
    let error = remote
        .copy_from(
            &local,
            &name,
            &here.entries()[&name],
            Expected::Present(&there.entries()[&name]),
            &run,
            &mut proceed,
        )
        .unwrap_err();
    assert!(
        matches!(error, ApplyError::DestinationChanged(_)),
        "{error:?}"
    );
    assert_eq!(
        fs::read(remote_directory.path().join("docs/a.txt")).unwrap(),
        b"edited meanwhile"
    );
}

/// PLAN.md §4.10: names reach the server composed, and entries are
/// found by any spelling, whichever the server holds.
#[test]
fn decomposed_names_are_written_composed_and_found_in_either_spelling() {
    let local_directory = tempfile::tempdir().unwrap();
    let remote_directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(remote_directory.path()) else {
        return;
    };
    assert_eq!(
        remote.name_matching(),
        NameMatching::new(CaseMatching::Exact, UnicodeMatching::Normalized)
    );
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    let options = PairOptions::default();
    let policy = options.metadata();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options.clone());
    let observe = |endpoint: &Endpoint| {
        endpoint
            .observe_from(
                policy,
                &Filter::none(),
                &std::collections::BTreeMap::new(),
                &mut proceed,
                &mut |_| {},
            )
            .unwrap()
    };
    let (folder, file) = ("cafe\u{301}", "cafe\u{301}/re\u{301}sume\u{301}.txt");
    let composed_file = "caf\u{e9}/r\u{e9}sum\u{e9}.txt";
    fs::create_dir(local_directory.path().join(folder)).unwrap();
    fs::write(local_directory.path().join(file), b"first").unwrap();

    let here = observe(&local);
    for name in [folder, file] {
        let name = path(name.as_bytes());
        remote
            .copy_from(
                &local,
                &name,
                &here.entries()[&name],
                Expected::Absent,
                &run,
                &mut proceed,
            )
            .unwrap();
    }
    let names = |directory: &Path| {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(remote_directory.path()), ["caf\u{e9}"]);
    assert_eq!(
        fs::read(remote_directory.path().join(composed_file)).unwrap(),
        b"first"
    );

    // The pair's decomposed name replaces and removes the composed file.
    fs::write(local_directory.path().join(file), b"second").unwrap();
    let here = observe(&local);
    let there = observe(&remote);
    let name = path(file.as_bytes());
    let stored = &there.entries()[&path(composed_file.as_bytes())];
    remote
        .copy_from(
            &local,
            &name,
            &here.entries()[&name],
            Expected::Present(stored),
            &run,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(
        names(&remote_directory.path().join("caf\u{e9}")),
        ["r\u{e9}sum\u{e9}.txt"]
    );
    assert_eq!(
        fs::read(remote_directory.path().join(composed_file)).unwrap(),
        b"second"
    );
    let there = observe(&remote);
    let stored = &there.entries()[&path(composed_file.as_bytes())];
    let later = RunScope::new(
        UNIX_EPOCH + Duration::from_secs(1),
        crate::test_pair(),
        options.clone(),
    );
    remote.remove(&name, stored, &later, &mut proceed).unwrap();
    assert!(names(&remote_directory.path().join("caf\u{e9}")).is_empty());

    // A name the server holds decomposed is found by its composed form.
    fs::write(remote_directory.path().join("nai\u{308}ve.txt"), b"x").unwrap();
    let Endpoint::Sftp(sftp) = &remote else {
        unreachable!()
    };
    assert!(
        sftp.attributes(&path("na\u{ef}ve.txt".as_bytes()))
            .unwrap()
            .is_some()
    );
    assert!(sftp.attributes(&path(b"naive.txt")).unwrap().is_none());
}

#[test]
fn identities_removals_and_pruning_follow_the_local_rules() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(directory.path()) else {
        return;
    };
    assert_eq!(remote.identity().unwrap(), None);
    let identity = remote.ensure_identity(Durability::Standard).unwrap();
    assert_eq!(remote.identity().unwrap(), Some(identity));
    assert_eq!(
        remote.ensure_identity(Durability::Standard).unwrap(),
        identity
    );

    fs::write(directory.path().join(".foldoverignore"), b"*.tmp\n").unwrap();
    assert_eq!(remote.ignore_rules().unwrap(), ["*.tmp"]);
    fs::write(directory.path().join("gone"), b"bye").unwrap();
    fs::create_dir(directory.path().join("empty")).unwrap();
    let options = PairOptions::default();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options.clone());
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    for name in [b"gone".as_slice(), b"empty"] {
        let name = path(name);
        remote
            .remove(&name, &observed.entries()[&name], &run, &mut proceed)
            .unwrap();
    }
    assert!(!directory.path().join("gone").exists());
    assert!(!directory.path().join("empty").exists());
    assert_eq!(remote.archived_runs().unwrap()[0].name(), run.name());
    let placed = remote
        .put_back(run.name(), &path(b"gone"), Durability::Standard)
        .unwrap();
    assert_eq!(placed, path(b"gone"));
    assert_eq!(fs::read(directory.path().join("gone")).unwrap(), b"bye");

    let pruned = remote
        .prune_archive(
            Duration::from_secs(1),
            SystemTime::now(),
            crate::Pruning::Everyone,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(pruned, 1);
    assert!(remote.archived_runs().unwrap().is_empty());
}

/// Sol review: with the only session lost and every reconnect refused,
/// readers waited for a session for as long as the outage lasted, and
/// cancelling waited for them.
#[test]
fn a_server_that_went_away_does_not_hold_up_cancelling() {
    const FILES: usize = 16;
    const PATIENCE: Duration = Duration::from_secs(60);

    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(server) = server() else {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    };
    for file in 0..FILES {
        fs::write(directory.path().join(format!("{file}.txt")), b"data").unwrap();
    }

    // Only the first session reaches the server, whose process id stays
    // the shell's through `exec`.
    let pid = logs.path().join("pid");
    let script = format!(
        "[ -e '{pid}' ] && exit 1; echo $$ > '{pid}'; exec '{server}' -d /",
        pid = pid.display(),
        server = server.display()
    );
    let endpoint = SftpEndpoint::spawn(
        Path::new("/bin/sh"),
        &[OsStr::new("-c"), OsStr::new(&script)],
        directory.path().as_os_str().as_encoded_bytes(),
    )
    .unwrap();

    // The first ask lets the root be listed; the next takes the server
    // away, and the one after cancels.
    let (sender, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut calls = 0;
        let observed = endpoint.observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut || {
                calls += 1;
                if calls == 2 {
                    let id = fs::read_to_string(&pid).unwrap();
                    std::process::Command::new("kill")
                        .args(["-9", id.trim()])
                        .status()
                        .unwrap();
                }
                match calls {
                    0..=2 => ScanControl::Continue,
                    _ => ScanControl::Cancel,
                }
            },
        );
        let _ = sender.send(observed.map(|_| ()));
    });

    // The lost connection or the cancel ends it, whichever lands first;
    // what must not happen is waiting on for the server.
    let observed = finished
        .recv_timeout(PATIENCE)
        .expect("the observation never ended");
    assert!(
        matches!(observed, Err(ScanError::Cancelled | ScanError::Io { .. })),
        "{observed:?}"
    );
}

/// Folders sort as `name/` across a run, so `a/x` falls between `a.txt`
/// and `a0`, and a page reads only the folders it reaches: `z` is unreadable
/// while the first page is listed.
#[test]
fn archived_items_page_in_path_order_without_listing_past_the_page() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let name = crate::local::archive::archive_name(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    let run = directory.path().join(".foldover/archive").join(&name);
    for folder in ["a", "z"] {
        fs::create_dir_all(run.join(folder)).unwrap();
    }
    for file in ["a-b", "a.txt", "a/x", "a0", "z/y"] {
        fs::write(run.join(file), b"data").unwrap();
    }
    let set_mode = |mode| fs::set_permissions(run.join("z"), fs::Permissions::from_mode(mode));
    let paths = |items: &[crate::ArchivedItem]| -> Vec<Vec<u8>> {
        items
            .iter()
            .map(|item| item.path().as_bytes().to_vec())
            .collect()
    };

    set_mode(0o000).unwrap();
    let first = remote.archived_items(&name, None, 3);
    set_mode(0o755).unwrap();

    let (first, more) = first.unwrap();
    assert_eq!(
        paths(&first),
        [b"a-b".to_vec(), b"a.txt".to_vec(), b"a/x".to_vec()]
    );
    assert!(more);
    let (rest, more) = remote
        .archived_items(&name, first.last().map(|item| item.path()), 3)
        .unwrap();
    assert_eq!(paths(&rest), [b"a0".to_vec(), b"z/y".to_vec()]);
    assert!(!more);
}

/// Review of composed names: put back found an archived item in either
/// spelling but renamed the spelling given, which failed.
#[test]
fn put_back_finds_an_archived_name_in_either_spelling() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(directory.path()) else {
        return;
    };
    let options = PairOptions::default();
    let run = RunScope::new(SystemTime::now(), crate::test_pair(), options.clone());
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    fs::write(directory.path().join(decomposed), b"kept").unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let name = path(decomposed.as_bytes());
    remote
        .remove(&name, &observed.entries()[&name], &run, &mut proceed)
        .unwrap();

    let placed = remote
        .put_back(run.name(), &path(composed.as_bytes()), Durability::Standard)
        .unwrap();
    assert_eq!(placed, path(composed.as_bytes()));
    assert_eq!(fs::read(directory.path().join(composed)).unwrap(), b"kept");
}

/// Review of nfc-writes: putting back a file whose folder is gone made
/// that folder's whole path composed, so a parent stored decomposed got
/// a composed twin beside it.
#[test]
fn put_back_remakes_a_missing_folder_inside_the_stored_spelling() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(directory.path()) else {
        return;
    };
    let options = PairOptions::default();
    let run = RunScope::new(SystemTime::now(), crate::test_pair(), options.clone());
    let decomposed = "cafe\u{301}";
    fs::create_dir_all(directory.path().join(decomposed).join("jobs")).unwrap();
    fs::write(
        directory.path().join(decomposed).join("jobs/a.txt"),
        b"kept",
    )
    .unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let name = path(format!("{decomposed}/jobs/a.txt").as_bytes());
    remote
        .remove(&name, &observed.entries()[&name], &run, &mut proceed)
        .unwrap();
    fs::remove_dir(directory.path().join(decomposed).join("jobs")).unwrap();

    remote
        .put_back(
            run.name(),
            &path("caf\u{e9}/jobs/a.txt".as_bytes()),
            Durability::Standard,
        )
        .unwrap();
    let names: Vec<String> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != ".foldover")
        .collect();
    assert_eq!(names, [decomposed]);
    assert_eq!(
        fs::read(directory.path().join(decomposed).join("jobs/a.txt")).unwrap(),
        b"kept"
    );
}

/// Review of nfc-writes: a copy kept beside a file in a folder with
/// another spelling held the session while finding that folder, which
/// needs the session too, and hung; so did a put-back there.
#[test]
fn keep_copy_in_a_folder_with_another_spelling_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let options = PairOptions::default();
    fs::create_dir(directory.path().join("cafe\u{301}")).unwrap();
    fs::write(directory.path().join("cafe\u{301}/menu.txt"), b"soup").unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    let name = path("cafe\u{301}/menu.txt".as_bytes());
    let version = observed.entries()[&name].version();

    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let kept = remote.keep_copy(&name, version, "Folder B", &options, &mut proceed);
        let _ = done.send(kept.is_ok());
    });
    assert_eq!(
        finished.recv_timeout(std::time::Duration::from_secs(20)),
        Ok(true)
    );
}

/// Review of moves: a move into a folder stored in another spelling made
/// a composed twin of it, then held the session while finding it, which
/// needs the session too, and hung.
#[test]
fn a_move_into_a_folder_with_another_spelling_lands_inside_it() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let options = PairOptions::default();
    let run = RunScope::new(SystemTime::now(), crate::test_pair(), options.clone());
    let decomposed = "cafe\u{301}";
    fs::create_dir(directory.path().join(decomposed)).unwrap();
    fs::write(directory.path().join("menu.txt"), b"soup").unwrap();
    let observed = remote
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
        )
        .unwrap();
    let from = path(b"menu.txt");
    let current = observed.entries()[&from].clone();
    let to = path("caf\u{e9}/old/menu.txt".as_bytes());

    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let moved = remote.move_entry(&from, &current, &to, &run, &mut proceed);
        let _ = done.send(moved.map_err(|error| error.to_string()));
    });
    assert_eq!(
        finished.recv_timeout(std::time::Duration::from_secs(20)),
        Ok(Ok(()))
    );
    let names: Vec<String> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != ".foldover")
        .collect();
    assert_eq!(names, [decomposed]);
    assert_eq!(
        fs::read(directory.path().join(decomposed).join("old/menu.txt")).unwrap(),
        b"soup"
    );
}

/// macOS CI: a server that ignores normalization, as a Mac's does, finds
/// an entry by either spelling, so a replacement took the spelling it
/// asked by. Its folder's listing tells the one stored.
#[test]
fn a_replaced_entry_keeps_the_spelling_its_folder_lists() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    fs::write(directory.path().join(composed), b"kept").unwrap();

    // Found by the other spelling, as on a Mac.
    let asked = sftp.remote(decomposed.as_bytes());
    let stored = sftp.remote(composed.as_bytes());
    assert_eq!(sftp.listed(&asked), stored);
    assert_eq!(sftp.listed(&stored), stored);
}

/// Ignored: how long a cached spelling lookup takes on folders of
/// 1k, 10k and 100k names. Three samples each, so a comparison keeps
/// the run's variance in view. Local subprocess timings against
/// `sftp-server`, not a LAN measurement.
#[test]
#[ignore]
fn cached_spelling_lookup_bench() {
    use std::time::Instant;

    const SAMPLES: usize = 3;
    const ITERATIONS: usize = 200;
    for &files in &[1_000usize, 10_000, 100_000] {
        let directory = tempfile::tempdir().unwrap();
        for file in 0..files {
            fs::write(directory.path().join(format!("file-{file:06}.txt")), b"").unwrap();
        }
        // One composed Unicode name keeps the folder's cache honest about
        // normalization even though almost every name is ASCII.
        fs::write(directory.path().join("caf\u{e9}.txt"), b"").unwrap();
        // An ask in another spelling that is absent, so the lookup walks
        // the whole cache before giving up.
        let asked = "/cafe\u{301}.missing";
        for sample in 0..SAMPLES {
            let Some(sftp) = sftp(directory.path()) else {
                return;
            };
            let asked = sftp.remote(asked.as_bytes());
            assert_eq!(sftp.listed(&asked), asked);
            let start = Instant::now();
            for _ in 0..ITERATIONS {
                std::hint::black_box(sftp.listed(&asked));
            }
            let elapsed = start.elapsed();
            eprintln!(
                "cached_spelling_lookup_bench files={files} sample={sample} \
                 total={elapsed:?} per_lookup={:?}",
                elapsed / ITERATIONS as u32,
            );
        }
    }
}

/// A renamed folder keeps its children on the server, so listings the
/// run cached under its old path must not answer for names that moved
/// with it.
#[test]
fn a_renamed_folder_drops_its_cached_listing() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    fs::create_dir(directory.path().join("old")).unwrap();
    fs::write(directory.path().join("old").join(composed), b"x").unwrap();

    // Fill the cache: the decomposed ask resolves through old/'s listing.
    let asked_old = sftp.remote(format!("old/{decomposed}").as_bytes());
    let stored_old = sftp.remote(format!("old/{composed}").as_bytes());
    assert_eq!(sftp.listed(&asked_old), stored_old);

    sftp.renamed(&sftp.remote(b"old"), &sftp.remote(b"new"))
        .unwrap();

    // The old path is gone: its cached names must not answer for it.
    assert_eq!(sftp.listed(&asked_old), asked_old);
    // The new path resolves freshly.
    let asked_new = sftp.remote(format!("new/{decomposed}").as_bytes());
    let stored_new = sftp.remote(format!("new/{composed}").as_bytes());
    assert_eq!(sftp.listed(&asked_new), stored_new);
}

/// Renaming over an existing folder destroys its whole tree, so views
/// cached under the target must not serve its old children.
#[test]
fn a_replacing_rename_drops_the_targets_cached_listings() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    fs::create_dir(directory.path().join("newer")).unwrap();
    fs::create_dir(directory.path().join("victim")).unwrap();
    fs::write(directory.path().join("victim").join(composed), b"old").unwrap();

    // Fill the cache: resolve the decomposed ask inside `victim`.
    let asked = sftp.remote(format!("victim/{decomposed}").as_bytes());
    let stored = sftp.remote(format!("victim/{composed}").as_bytes());
    assert_eq!(sftp.listed(&asked), stored);

    // POSIX rename only replaces an *empty* directory, so vacate
    // `victim` behind the cache's back — the cached view still holds
    // the child, which is exactly the stale entry `mark_under` drops.
    fs::remove_file(directory.path().join("victim").join(composed)).unwrap();

    if sftp
        .rename_replacing(&sftp.remote(b"newer"), &sftp.remote(b"victim"))
        .is_err()
    {
        // The server lacks posix-rename; the path is untested.
        return;
    }

    // victim/ holds newer/'s tree now — empty. The cached child must
    // not answer.
    assert_eq!(sftp.listed(&asked), asked);
    assert_eq!(sftp.listed(&stored), stored);
}

/// The run's own add, remove and move keep the cached listing exact,
/// so a decomposed ask resolves through them.
#[test]
fn note_added_removed_and_moved_update_the_cached_spelling() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    let asked = sftp.remote(decomposed.as_bytes());
    let stored = sftp.remote(composed.as_bytes());

    // Nothing is cached yet, so the decomposed ask does not resolve.
    assert_eq!(sftp.listed(&asked), asked);

    // A tracked add resolves it; a tracked move uncovers it again.
    sftp.note_added(&stored);
    assert_eq!(sftp.listed(&asked), stored);
    sftp.note_moved(&stored, &sftp.remote(b"plain.txt"));
    assert_eq!(sftp.listed(&asked), asked);

    // A tracked remove drops the name for good.
    sftp.note_added(&stored);
    assert_eq!(sftp.listed(&asked), stored);
    sftp.note_removed(&stored);
    assert_eq!(sftp.listed(&asked), asked);
}

/// A cached spelling lookup composes the asked name once, not every
/// name in the folder. This is the failing-before test: the linear scan
/// this index replaced composed all 10k cached names before finding the
/// match at the end.
#[test]
fn a_cached_spelling_lookup_normalizes_once() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    let asked = sftp.remote(decomposed.as_bytes());
    let stored = sftp.remote(composed.as_bytes());
    // Prime the folder's cache empty, then fill it. The match is last,
    // so the scan this index replaced walked the whole folder.
    assert_eq!(sftp.listed(&asked), asked);
    for file in 0..10_000 {
        let name = format!("file-{file:05}.txt");
        sftp.note_added(&sftp.remote(name.as_bytes()));
    }
    sftp.note_added(&stored);

    super::spelling::reset_compose_calls();
    assert_eq!(sftp.listed(&asked), stored);
    assert!(
        super::spelling::compose_call_count() <= 2,
        "the cached lookup composed {} names",
        super::spelling::compose_call_count()
    );
}

/// A view marked Dirty answers nothing until a fresh listing: an entry
/// that appeared behind the cache's back resolves after a refetch.
#[test]
fn a_dirty_view_refetches() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    let asked = sftp.remote(decomposed.as_bytes());
    let stored = sftp.remote(composed.as_bytes());

    // Prime: an empty folder, so the ask does not resolve.
    assert_eq!(sftp.listed(&asked), asked);

    // The file appears behind the cache's back; forgetting its parent
    // forces the next ask to refetch.
    fs::write(directory.path().join(composed), b"x").unwrap();
    sftp.forget_parent(&stored);
    assert_eq!(sftp.listed(&asked), stored);
}

/// A mutation while a listing is in flight leaves the folder Dirty, so
/// the snapshot the fetch returns cannot be stored.
#[test]
fn a_mutation_during_a_fetch_leaves_the_folder_dirty() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    // A read in flight: the root's view is Fetching.
    let root = sftp.path().to_vec();
    sftp.listings.lock().unwrap().fetching(&root);
    sftp.note_added(&sftp.remote(b"arrived"));
    assert!(sftp.listings.lock().unwrap().is_dirty(&root));
}

/// A rename whose answer never arrives may have landed, so every view
/// it could have touched must stop answering until a fresh listing.
#[test]
fn a_lost_rename_answer_drops_the_views() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = lost_rename(directory.path()) else {
        return;
    };
    let (decomposed, composed) = ("cafe\u{301}.txt", "caf\u{e9}.txt");
    fs::create_dir(directory.path().join("old")).unwrap();
    fs::write(directory.path().join("old").join(composed), b"x").unwrap();

    // Fill the cache: the decomposed ask resolves through old/'s listing.
    let asked_old = sftp.remote(format!("old/{decomposed}").as_bytes());
    let stored_old = sftp.remote(format!("old/{composed}").as_bytes());
    assert_eq!(sftp.listed(&asked_old), stored_old);

    // The rename lands, but its answer never arrives.
    let error = sftp
        .renamed(&sftp.remote(b"old"), &sftp.remote(b"new"))
        .unwrap_err();
    assert!(!SftpEndpoint::answered(&error), "{error:?}");

    // The lost answer dropped the views, so the next ask refetches: the
    // old folder is gone and the new one resolves.
    assert_eq!(sftp.listed(&asked_old), asked_old);
    let asked_new = sftp.remote(format!("new/{decomposed}").as_bytes());
    let stored_new = sftp.remote(format!("new/{composed}").as_bytes());
    assert_eq!(sftp.listed(&asked_new), stored_new);
}

/// Concurrent lookups and mutations on one folder stay consistent: a
/// name resolves exactly while it is cached.
#[test]
fn concurrent_cached_lookups_and_mutations_stay_consistent() {
    let directory = tempfile::tempdir().unwrap();
    let Some(sftp) = sftp(directory.path()) else {
        return;
    };
    let sftp = Arc::new(sftp);
    // Prime the root listing, empty, so the cache holds it.
    let asked = sftp.remote("cafe\u{301}.txt".as_bytes());
    assert_eq!(sftp.listed(&asked), asked);

    const THREADS: usize = 4;
    const STEPS: usize = 100;
    let mut threads = Vec::new();
    for thread in 0..THREADS {
        let sftp = Arc::clone(&sftp);
        threads.push(std::thread::spawn(move || {
            for step in 0..STEPS {
                let name = format!("caf\u{e9}-{thread}-{step:03}.txt");
                let stored = sftp.remote(name.as_bytes());
                let asked = sftp.remote(format!("cafe\u{301}-{thread}-{step:03}.txt").as_bytes());
                sftp.note_added(&stored);
                assert_eq!(sftp.listed(&asked), stored);
                if step % 2 == 0 {
                    sftp.note_removed(&stored);
                    assert_eq!(sftp.listed(&asked), asked, "{name} should be gone");
                }
            }
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    // Every surviving name resolves; every removed one does not.
    for thread in 0..THREADS {
        for step in 0..STEPS {
            let name = format!("caf\u{e9}-{thread}-{step:03}.txt");
            let stored = sftp.remote(name.as_bytes());
            let asked = sftp.remote(format!("cafe\u{301}-{thread}-{step:03}.txt").as_bytes());
            if step % 2 == 0 {
                assert_eq!(sftp.listed(&asked), asked, "{name} should be gone");
            } else {
                assert_eq!(sftp.listed(&asked), stored, "{name}");
            }
        }
    }
}

/// `Durability::Full` cannot be promised over SFTP at all: namespace
/// changes have no protocol flush. Every mutating entry point must
/// reject it before touching the server, whatever the server offers.
#[test]
fn full_durability_is_rejected_before_any_write() {
    // A capable server, offering fsync.
    let directory = tempfile::tempdir().unwrap();
    if let Some(remote) = remote(directory.path()) {
        full_durability_is_rejected(&remote, directory.path());
    }
    // One without the extension behaves identically.
    let directory = tempfile::tempdir().unwrap();
    if let Some(endpoint) = without_fsync(directory.path()) {
        full_durability_is_rejected(&Endpoint::Sftp(endpoint), directory.path());
    }
}

fn full_durability_is_rejected(remote: &Endpoint, root: &Path) {
    let policy = MetadataPolicy::default();
    let full = PairOptions::new(policy, Durability::Full);
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), full.clone());

    // The identity write refuses before `.foldover` is created.
    let error = remote.ensure_identity(Durability::Full).unwrap_err();
    assert!(
        matches!(error, ApplyError::DurabilityUnsupported(_)),
        "{error:?}"
    );
    assert!(!root.join(".foldover").exists());

    // A local file copied to the server under Full is rejected; the
    // reverse direction is fine, since a local folder can flush.
    let local_directory = tempfile::tempdir().unwrap();
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    fs::write(local_directory.path().join("report"), vec![5; 40_000]).unwrap();
    fs::write(root.join("original"), b"keep me").unwrap();
    let observe = |endpoint: &Endpoint| {
        endpoint
            .observe_from(
                policy,
                &Filter::none(),
                &std::collections::BTreeMap::new(),
                &mut proceed,
                &mut |_| {},
            )
            .unwrap()
    };
    let here = observe(&local);
    let there = observe(remote);
    let name = path(b"report");
    let error = remote
        .copy_from(
            &local,
            &name,
            &here.entries()[&name],
            Expected::Absent,
            &run,
            &mut proceed,
        )
        .unwrap_err();
    assert!(
        matches!(error, ApplyError::DurabilityUnsupported(_)),
        "{error:?}"
    );
    let name = path(b"original");
    local
        .copy_from(
            remote,
            &name,
            &there.entries()[&name],
            Expected::Absent,
            &run,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(
        fs::read(local_directory.path().join("original")).unwrap(),
        b"keep me"
    );
    fs::remove_file(local_directory.path().join("original")).unwrap();

    // Metadata-only changes, removals, leftover recovery and conflict
    // copies all mutate the server: each refuses under Full.
    let entry = &there.entries()[&name];
    assert!(matches!(
        remote.update_metadata_from(&local, &name, entry, entry, &run, &mut proceed),
        Err(ApplyError::DurabilityUnsupported(_))
    ));
    assert!(matches!(
        remote.remove(&name, entry, &run, &mut proceed),
        Err(ApplyError::DurabilityUnsupported(_))
    ));
    let version = entry.version();
    assert!(matches!(
        remote.keep_copy(&name, version, "Folder B", &full, &mut proceed),
        Err(ApplyError::DurabilityUnsupported(_))
    ));
    let leftover = path(b".foldover-tmp-deadbeef");
    fs::write(root.join(".foldover-tmp-deadbeef"), b"half").unwrap();
    assert!(matches!(
        remote.recover_leftover(&leftover, &run, &mut proceed),
        Err(ApplyError::DurabilityUnsupported(_))
    ));

    // Nothing was published, staged or archived; the source is intact.
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [".foldover-tmp-deadbeef", "original"], "{names:?}");
    assert_eq!(fs::read(root.join("original")).unwrap(), b"keep me");

    // Standard writes all still work on the same server.
    let standard = PairOptions::new(policy, Durability::Standard);
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), standard.clone());
    fs::remove_file(root.join(".foldover-tmp-deadbeef")).unwrap();
    let identity = remote.ensure_identity(Durability::Standard).unwrap();
    assert_eq!(remote.identity().unwrap(), Some(identity));
    remote
        .keep_copy(&name, version, "Folder B", &standard, &mut proceed)
        .unwrap();
    remote
        .copy_from(
            &local,
            &path(b"report"),
            &here.entries()[&path(b"report")],
            Expected::Absent,
            &run,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(fs::read(root.join("report")).unwrap(), vec![5; 40_000]);
    let observed = observe(remote);
    remote
        .remove(&name, &observed.entries()[&name], &run, &mut proceed)
        .unwrap();
    assert!(!root.join("original").exists());
}

/// The lease primitives over SFTP: a create is exclusive, a promoted
/// claim replaces the lock, and removal tolerates a missing file.
#[test]
fn lock_files_are_created_exclusively_and_replaced_by_a_promoted_claim() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    assert!(remote.create_lock_file(LockFile::Lock, b"first").unwrap());
    assert!(!remote.create_lock_file(LockFile::Lock, b"second").unwrap());
    assert_eq!(
        remote.read_lock_file(LockFile::Lock).unwrap().as_deref(),
        Some(&b"first"[..])
    );

    assert!(remote.create_lock_file(LockFile::Claim, b"claim").unwrap());
    remote.promote_claim().unwrap();
    assert_eq!(
        remote.read_lock_file(LockFile::Lock).unwrap().as_deref(),
        Some(&b"claim"[..])
    );
    assert_eq!(remote.read_lock_file(LockFile::Claim).unwrap(), None);

    remote.remove_lock_file(LockFile::Lock).unwrap();
    remote.remove_lock_file(LockFile::Lock).unwrap();
    let left = fs::read_dir(directory.path().join(".foldover")).unwrap();
    assert_eq!(left.count(), 0, "temporary files were left behind");
}

/// Lease creation uses SFTP's exclusive open rather than relying on an
/// ordinary rename refusing replacement, which is not universal.
#[test]
fn exclusive_lock_creation_does_not_depend_on_rename_refusing_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = replacing_rename(directory.path()) else {
        return;
    };

    // Prove the fixture's ordinary rename really does replace its target.
    let source = directory.path().join("rename-source");
    let target = directory.path().join("rename-target");
    fs::write(&source, b"replacement").unwrap();
    fs::write(&target, b"old").unwrap();
    remote
        .renamed(
            &remote.remote(b"rename-source"),
            &remote.remote(b"rename-target"),
        )
        .unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read(target).unwrap(), b"replacement");

    assert!(remote.create_lock_file(LockFile::Lock, b"first").unwrap());
    assert!(!remote.create_lock_file(LockFile::Lock, b"second").unwrap());
    assert_eq!(
        remote.read_lock_file(LockFile::Lock).unwrap().as_deref(),
        Some(&b"first"[..])
    );
}

/// A creator delayed after writing must not claim a successor's replacement
/// as its own lock when its CLOSE reply finally arrives.
#[test]
fn exclusive_lock_creation_verifies_the_final_record() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = replacing_rename(directory.path()) else {
        return;
    };
    let lock = directory.path().join(".foldover/lock");
    let replacement = directory.path().join("successor-lock");

    let created = std::thread::scope(|scope| {
        let creator = scope.spawn(|| remote.create_lock_file(LockFile::Lock, b"first"));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fs::read(&lock).ok().as_deref() != Some(&b"first"[..]) {
            assert!(
                std::time::Instant::now() < deadline,
                "lock was never written"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        fs::write(&replacement, b"successor").unwrap();
        fs::rename(&replacement, &lock).unwrap();
        creator.join().unwrap().unwrap()
    });

    assert!(!created);
    assert_eq!(fs::read(lock).unwrap(), b"successor");
}

/// Review of bandwidth: a cancel that came while a streamed copy waited
/// for its share of the pair's limit failed the copy instead of
/// cancelling it.
#[test]
fn a_cancel_during_a_bandwidth_wait_cancels_the_copy() {
    let local_directory = tempfile::tempdir().unwrap();
    let remote_directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(remote_directory.path()) else {
        return;
    };
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    // Ten seconds of data at the lowest limit.
    let options = PairOptions::default()
        .with_bandwidth_limit(Some(100_000))
        .unwrap();
    fs::write(local_directory.path().join("big.bin"), vec![7; 1_000_000]).unwrap();
    let here = local
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &std::collections::BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options);
    let name = path(b"big.bin");

    // The first chunk's wait outlasts the cancel.
    let started = std::time::Instant::now();
    let copied = remote.copy_from(
        &local,
        &name,
        &here.entries()[&name],
        Expected::Absent,
        &run,
        &mut || match started.elapsed() > std::time::Duration::from_millis(150) {
            true => ScanControl::Cancel,
            false => ScanControl::Continue,
        },
    );
    assert!(
        matches!(copied, Err(ApplyError::Scan(ScanError::Cancelled))),
        "{copied:?}"
    );
}

#[test]
fn cached_spelling_writes_cannot_exceed_the_byte_budget() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("café"), b"data").unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let _ = remote.listed(&remote.remote("café".as_bytes()));
    for index in 0..50_000 {
        let name = format!("{index:06}{}", "x".repeat(240));
        remote.note_added(&remote.remote(name.as_bytes()));
        assert!(remote.listings.lock().unwrap().retained_bytes() <= 32 * 1024 * 1024);
    }
}

const SSH_FXP_OPEN: u64 = 3;

/// Set `name`'s modification time `offset` seconds from now; negative is
/// in the past, as a server clock behind this Mac's would show it.
fn modified_at(directory: &Path, name: &str, offset: i64) {
    let now = SystemTime::now();
    let at = if offset < 0 {
        now - Duration::from_secs(offset.unsigned_abs())
    } else {
        now + Duration::from_secs(offset.unsigned_abs())
    };
    fs::File::options()
        .write(true)
        .open(directory.join(name))
        .unwrap()
        .set_modified(at)
        .unwrap();
}

fn observe_trusting(
    remote: &SftpEndpoint,
    previous: foldover_types::PathMap<ObservedEntry>,
    trust: StatTrust,
) -> Observation {
    remote
        .observe_owned(
            PairOptions::default().metadata(),
            &Filter::none(),
            previous,
            Arc::new(foldover_types::PathMap::new()),
            foldover_types::Side::Right,
            crate::ObservationHints::default(),
            trust,
            &mut proceed,
            &mut |_| {},
        )
        .unwrap()
}

/// ADR 0057: where stats are trusted, a file modified more than an hour
/// before it was read is proved by its stat and opened no more. A file
/// modified within the hour, or after the read by a server clock ahead of
/// this Mac's, a changed stat, and every file where stats are not
/// trusted, are read.
#[test]
fn settled_remote_stats_prove_versions_only_where_trusted() {
    let directory = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("packets");
    let Some(remote) = counted(directory.path(), &log) else {
        return;
    };
    const HOUR: i64 = 60 * 60;
    // Ten minutes either side of the hour, so a slow run cannot cross it.
    const MARGIN: i64 = 10 * 60;
    for (name, offset) in [
        ("settled", -HOUR - MARGIN),
        ("resized", -HOUR - MARGIN),
        ("within", -HOUR + MARGIN),
        ("ahead", 30 * 60),
    ] {
        fs::write(directory.path().join(name), name).unwrap();
        modified_at(directory.path(), name, offset);
    }
    fs::create_dir(directory.path().join("folder")).unwrap();
    std::os::unix::fs::symlink("settled", directory.path().join("link")).unwrap();

    let first = observe_trusting(&remote, foldover_types::PathMap::new(), StatTrust::Reuse);
    let versions = first.versions();
    let opened = requests(&log, SSH_FXP_OPEN);
    assert_eq!(opened, 4, "every file is read once");

    let again = observe_trusting(&remote, first.into_snapshot(), StatTrust::Reuse);
    assert_eq!(again.versions(), versions);
    assert_eq!(
        requests(&log, SSH_FXP_OPEN) - opened,
        2,
        "only the unsettled files are read again"
    );

    fs::write(directory.path().join("resized"), b"longer content").unwrap();
    modified_at(directory.path(), "resized", -HOUR - MARGIN);
    let opened = requests(&log, SSH_FXP_OPEN);
    let changed = observe_trusting(&remote, again.into_snapshot(), StatTrust::Reuse);
    assert_ne!(changed.versions(), versions);
    assert_eq!(requests(&log, SSH_FXP_OPEN) - opened, 3);

    let opened = requests(&log, SSH_FXP_OPEN);
    observe_trusting(&remote, changed.into_snapshot(), StatTrust::Read);
    assert_eq!(requests(&log, SSH_FXP_OPEN) - opened, 4);
}

/// ADR 0057: a confirming read records its time where stats are trusted,
/// so a fingerprint can settle; elsewhere the stored one stands and the
/// snapshot is not rewritten.
#[test]
fn confirming_reads_refresh_fingerprints_only_where_trusted() {
    let directory = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("fresh"), b"fresh").unwrap();
    for remote in [
        sftp(directory.path()),
        pooled(directory.path(), &logs.path().join("sessions")),
    ] {
        let Some(remote) = remote else { return };
        for (trust, rewritten) in [(StatTrust::Read, false), (StatTrust::Reuse, true)] {
            let first = observe_trusting(&remote, foldover_types::PathMap::new(), trust);
            let mut again = observe_trusting(&remote, first.into_snapshot(), trust);
            assert_eq!(again.finish_snapshot(), Some(rewritten), "{trust:?}");
        }
    }

    // Folders and links are read every run and never proved by stat, so
    // their confirming reads rewrite nothing.
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    fs::create_dir(directory.path().join("folder")).unwrap();
    std::os::unix::fs::symlink("folder", directory.path().join("link")).unwrap();
    let first = observe_trusting(&remote, foldover_types::PathMap::new(), StatTrust::Reuse);
    let mut again = observe_trusting(&remote, first.into_snapshot(), StatTrust::Reuse);
    assert_eq!(again.finish_snapshot(), Some(false));
}

#[test]
fn remote_stat_reuse_requires_more_than_an_hour_at_read_start() {
    let at = SystemTime::now();
    let fingerprint = Fingerprint::from_key(b"sftp-stat".to_vec(), 5, at);
    let hour = Duration::from_secs(3600);
    for (modified, reusable) in [
        (at - hour - Duration::from_secs(1), true),
        (at - hour, false),
        (at - hour + Duration::from_secs(1), false),
        (at + hour, false),
    ] {
        assert_eq!(
            fingerprint.proves_remote_unchanged(b"sftp-stat", 5, modified),
            reusable
        );
    }
}

/// `stat_key` writes placeholders for a missing size or modification
/// time, which match each other; such a stat proves nothing.
#[test]
fn incomplete_remote_stats_prove_nothing() {
    let settled = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    let seconds = settled.duration_since(UNIX_EPOCH).unwrap().as_secs() as u32;
    let complete = Attributes {
        size: Some(4),
        owner: Some((501, 20)),
        permissions: Some(0o100_644),
        times: Some((seconds, seconds)),
    };
    let incomplete = [
        Attributes {
            size: None,
            ..complete
        },
        Attributes {
            times: None,
            ..complete
        },
    ];
    let path = path(b"file");
    let entry = |attributes: &Attributes, content| {
        ObservedEntry::new(
            EntryVersion::new(content, Digest::from_bytes([0; 32])),
            Fingerprint::from_key(
                stat_key(attributes),
                attributes.size.unwrap_or(0),
                SystemTime::now(),
            ),
        )
    };
    let file = foldover_types::EntryContent::File(Digest::from_bytes([1; 32]));
    let wrong = BTreeMap::from([(
        path.clone(),
        entry(&complete, foldover_types::EntryContent::Directory),
    )]);
    assert!(reusable(&path, &complete, &Cache::Borrowed(&wrong), StatTrust::Reuse).is_none());
    let previous = BTreeMap::from([(path.clone(), entry(&complete, file))]);
    let cache = Cache::Borrowed(&previous);
    assert!(reusable(&path, &complete, &cache, StatTrust::Reuse).is_some());
    assert!(reusable(&path, &complete, &cache, StatTrust::Read).is_none());
    for attributes in incomplete {
        let previous = BTreeMap::from([(path.clone(), entry(&attributes, file))]);
        let cache = Cache::Borrowed(&previous);
        assert!(reusable(&path, &attributes, &cache, StatTrust::Reuse).is_none());
    }
}

/// ADR 0056: a copy to a server reports the file as an observation would
/// list it, so where stats are trusted the next observation reuses it
/// without opening it.
#[test]
fn a_copy_to_a_server_reports_what_the_next_observation_reuses() {
    let local_directory = tempfile::tempdir().unwrap();
    let remote_directory = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("packets");
    let Some(remote) = counted(remote_directory.path(), &log) else {
        return;
    };
    let remote = Endpoint::Sftp(remote);
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    let options = PairOptions::default();
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options.clone());
    fs::write(local_directory.path().join("settled"), b"old content").unwrap();
    modified_at(local_directory.path(), "settled", -2 * 60 * 60);
    let here = local
        .observe_from(
            options.metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let name = path(b"settled");
    let written = remote
        .copy_written(
            &local,
            &name,
            &here.entries()[&name],
            Expected::Absent,
            &run,
            &mut proceed,
        )
        .unwrap();
    let observed = written.observed.expect("a placed file is listed");
    assert_eq!(observed.version(), written.version);

    let Endpoint::Sftp(sftp) = &remote else {
        unreachable!()
    };
    let opened = requests(&log, SSH_FXP_OPEN);
    let previous = foldover_types::PathMap::from_iter([(name.clone(), observed)]);
    let next = observe_trusting(sftp, previous, StatTrust::Reuse);
    assert_eq!(next.entries()[&name].version(), written.version);
    assert_eq!(requests(&log, SSH_FXP_OPEN), opened);
}

const SSH_FXP_WRITE: u64 = 6;
const RESUMABLE: usize = 20 * 1024 * 1024;

/// Bytes no two offsets of which repeat within a file this size.
fn resumable_content() -> Vec<u8> {
    (0..RESUMABLE as u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

/// A local folder with `big`, an SFTP folder that keeps records, and the
/// copy's inputs.
struct Resumable {
    local: Endpoint,
    remote: Endpoint,
    remote_directory: tempfile::TempDir,
    local_directory: tempfile::TempDir,
    _logs: tempfile::TempDir,
    log: PathBuf,
    entry: ObservedEntry,
    content: Vec<u8>,
    /// When `copy` and `copy_with` begin: an hour after the fixture wrote
    /// `big`, since nothing a test does makes a change time old.
    later: SystemTime,
}

fn resumable() -> Option<Resumable> {
    let remote_directory = tempfile::tempdir().unwrap();
    fs::create_dir(remote_directory.path().join(".foldover")).unwrap();
    let logs = tempfile::tempdir().unwrap();
    let remote = counted(remote_directory.path(), &logs.path().join("packets"))?;
    Some(resumable_over(remote, remote_directory, logs))
}

/// `resumable` over `remote`, a server on `remote_directory`.
fn resumable_over(
    remote: SftpEndpoint,
    remote_directory: tempfile::TempDir,
    logs: tempfile::TempDir,
) -> Resumable {
    let local_directory = tempfile::tempdir().unwrap();
    let log = logs.path().join("packets");
    let remote = Endpoint::Sftp(remote);
    let local = Endpoint::Local(LocalEndpoint::open(local_directory.path()).unwrap());
    let content = resumable_content();
    let big = local_directory.path().join("big");
    fs::write(&big, &content).unwrap();
    // A file modified or changed moments ago stages nothing another copy
    // continues: the modification time is put back, and `later` is past
    // the change time that doing so leaves.
    fs::File::options()
        .write(true)
        .open(&big)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    let later = SystemTime::now() + Duration::from_secs(60 * 60);
    let here = local
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let entry = here.entries()[&path(b"big")].clone();
    Resumable {
        local,
        remote,
        remote_directory,
        local_directory,
        _logs: logs,
        log,
        entry,
        content,
        later,
    }
}

impl Resumable {
    /// Where a copy of `big`, in the state it is in now, stages.
    fn partial(&self) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;

        PathBuf::from(OsStr::from_bytes(&self.claimed().remote))
    }

    fn claimed(&self) -> Partial<'_> {
        let (Endpoint::Local(local), Endpoint::Sftp(remote)) = (&self.local, &self.remote) else {
            unreachable!()
        };
        let foldover_types::EntryContent::File(content) = self.entry.version().content() else {
            unreachable!()
        };
        let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
        let entry = local
            .source_entry(&path(b"big"), &self.entry, &run, &mut proceed)
            .unwrap();
        let state = LocalEndpoint::source_state(&entry, self.later)
            .expect("the fixture's file is settled by then");
        remote
            .claim_partial(content, state, self.entry.size())
            .unwrap()
    }

    /// `big` as the local folder holds it now.
    fn observed(&self) -> ObservedEntry {
        self.observed_with(PairOptions::default().metadata())
    }

    fn observed_with(&self, policy: MetadataPolicy) -> ObservedEntry {
        let here = self
            .local
            .observe_from(
                policy,
                &Filter::none(),
                &BTreeMap::new(),
                &mut proceed,
                &mut |_| {},
            )
            .unwrap();
        here.entries()[&path(b"big")].clone()
    }

    fn copy(&self, run: &RunScope) -> Result<EntryVersion, ApplyError> {
        self.copy_with(&self.entry, run, &mut proceed)
    }

    /// Copy `big`, planned as `entry`, to the server at `later`.
    fn copy_with(
        &self,
        entry: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ApplyError> {
        self.copy_at(self.later, entry, run, control)
    }

    /// Copy `big`, planned as `entry`, to the server as a copy that
    /// begins at `began` does.
    fn copy_at(
        &self,
        began: SystemTime,
        entry: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ApplyError> {
        transfer::copy_at(
            began,
            &self.remote,
            &self.local,
            &path(b"big"),
            entry,
            Expected::Absent,
            run,
            control,
        )
        .map(|written| written.version)
    }
}

/// ADR 0058: a copy to a server the agent stopped during leaves its data
/// staged by content; the next copy sends only what follows the
/// acknowledged part, here 18 MiB kept with garbage in the unanswered
/// window after it, and the placed file is whole.
#[test]
fn a_stopped_copy_to_a_server_resumes_after_its_acknowledged_writes() {
    let Some(pair) = resumable() else { return };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    let kept = 18 * 1024 * 1024;
    let window = foldover_net::sftp::WRITE_WINDOW_BYTES as usize;
    let mut stopped = pair.content[..kept].to_vec();
    stopped[kept - window / 2..].fill(0xa5);
    fs::create_dir(pair.remote_directory.path().join(".foldover/partial")).unwrap();
    fs::write(pair.partial(), &stopped).unwrap();

    let writes = requests(&pair.log, SSH_FXP_WRITE);
    let stored = pair.copy(&run).unwrap();
    assert_eq!(stored.content(), pair.entry.version().content());
    assert_eq!(
        fs::read(pair.remote_directory.path().join("big")).unwrap(),
        pair.content
    );
    assert!(!pair.partial().exists(), "the partial became the file");
    let sent = requests(&pair.log, SSH_FXP_WRITE) - writes;
    let rest = (RESUMABLE - (kept - window)).div_ceil(32 * 1024);
    assert_eq!(sent, rest);
}

#[test]
fn a_short_partial_upload_does_not_report_completion() {
    let Some(pair) = resumable() else { return };
    let Endpoint::Sftp(remote) = &pair.remote else {
        unreachable!()
    };
    let partial = pair.claimed();
    let result = remote.upload_partial_on(
        &mut remote.session(),
        &partial,
        DEFAULT_FILE,
        Propagation::Ignore,
        Durability::default(),
        |_, sink| sink(b"short"),
    );
    assert!(result.is_err(), "the full file has not been written");
}

/// An older agent could leave the partial with the source's read-only mode.
#[test]
fn a_read_only_partial_resumes_with_the_sources_permissions() {
    use foldover_types::Propagation::Sync;
    use std::os::unix::fs::PermissionsExt;

    let Some(mut pair) = resumable() else { return };
    let readonly = fs::Permissions::from_mode(0o444);
    fs::set_permissions(pair.local_directory.path().join("big"), readonly.clone()).unwrap();
    pair.entry = pair.observed();
    let partial = pair.partial();
    fs::create_dir(partial.parent().unwrap()).unwrap();
    let kept = RESUMABLE / 2;
    fs::write(&partial, &pair.content[..kept]).unwrap();
    fs::set_permissions(&partial, readonly).unwrap();
    let policy = MetadataPolicy::new(Sync, Sync, Sync);
    let run = RunScope::new(
        UNIX_EPOCH,
        crate::test_pair(),
        PairOptions::default().with_metadata(policy),
    );
    let writes = requests(&pair.log, SSH_FXP_WRITE);
    pair.copy_with(&pair.observed_with(policy), &run, &mut proceed)
        .unwrap();
    let target = pair.remote_directory.path().join("big");
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o444
    );
    assert!(fs::read(target).unwrap() == pair.content);
    let resent = RESUMABLE - kept + foldover_net::sftp::WRITE_WINDOW_BYTES as usize;
    assert_eq!(
        requests(&pair.log, SSH_FXP_WRITE) - writes,
        resent.div_ceil(32 * 1024)
    );
}

/// A resumed file gets the same permissions as a fresh copy under the current settings.
#[test]
fn a_resumed_partial_uses_the_current_permission_policy() {
    use foldover_types::Propagation::{Ignore, Sync};
    use std::os::unix::fs::PermissionsExt;

    for (first, next) in [(Sync, Ignore), (Ignore, Sync)] {
        let Some(mut pair) = resumable() else { return };
        fs::set_permissions(
            pair.local_directory.path().join("big"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        pair.entry = pair.observed();
        let partial = pair.partial();
        let run = |policy| {
            RunScope::new(
                UNIX_EPOCH,
                crate::test_pair(),
                PairOptions::default().with_metadata(policy),
            )
        };
        let first = MetadataPolicy::new(Sync, Sync, first);
        let stopped = pair.copy_with(&pair.observed_with(first), &run(first), &mut || {
            if fs::metadata(&partial).is_ok_and(|file| file.len() >= 4 * 1024 * 1024) {
                ScanControl::Cancel
            } else {
                ScanControl::Continue
            }
        });
        assert!(matches!(
            stopped,
            Err(ApplyError::Scan(ScanError::Cancelled))
        ));
        let kept = fs::metadata(&partial).unwrap().len() as usize;
        let writes = requests(&pair.log, SSH_FXP_WRITE);
        let next = MetadataPolicy::new(Sync, Sync, next);
        let entry = pair.observed_with(next);
        pair.copy_with(&entry, &run(next), &mut proceed).unwrap();
        let target = pair.remote_directory.path().join("big");
        let resent = RESUMABLE - kept + foldover_net::sftp::WRITE_WINDOW_BYTES as usize;
        assert_eq!(
            requests(&pair.log, SSH_FXP_WRITE) - writes,
            resent.div_ceil(32 * 1024)
        );
        assert!(fs::read(&target).unwrap() == pair.content);
        let resumed_mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        fs::remove_file(&target).unwrap();
        pair.copy_with(&entry, &run(next), &mut proceed).unwrap();
        let fresh_mode = fs::metadata(target).unwrap().permissions().mode() & 0o777;
        let expected_mode = match next.permissions() {
            Ignore => 0o640,
            Sync => 0o600,
        };
        assert_eq!(fresh_mode, expected_mode);
        assert_eq!(resumed_mode, fresh_mode, "{next:?}");
    }
}

/// A partial longer than the file it would become is not this copy's.
#[test]
fn an_oversized_partial_starts_the_copy_over() {
    let Some(pair) = resumable() else { return };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    fs::create_dir(pair.remote_directory.path().join(".foldover/partial")).unwrap();
    fs::write(pair.partial(), vec![1; RESUMABLE + 1]).unwrap();
    pair.copy(&run).unwrap();
    assert_eq!(
        fs::read(pair.remote_directory.path().join("big")).unwrap(),
        pair.content
    );
}

/// A folder that keeps no records keeps no partial either.
#[test]
fn a_server_folder_without_records_stages_beside_the_file() {
    let Some(pair) = resumable() else { return };
    let run =
        RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default()).without_archive();
    pair.copy(&run).unwrap();
    assert!(
        !pair
            .remote_directory
            .path()
            .join(".foldover/partial")
            .exists()
    );
    assert_eq!(
        fs::read(pair.remote_directory.path().join("big")).unwrap(),
        pair.content
    );
}

/// A copy stopped by a person keeps what the server acknowledged, and the
/// next copy of the content finishes it.
#[test]
fn a_cancelled_copy_to_a_server_keeps_its_partial_for_the_next() {
    let Some(pair) = resumable() else { return };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    let partial = pair.partial();
    let stopped = pair.copy_with(&pair.entry, &run, &mut || match fs::metadata(&partial) {
        Ok(staged) if staged.len() >= 4 * 1024 * 1024 => ScanControl::Cancel,
        _ => ScanControl::Continue,
    });
    assert!(matches!(
        stopped,
        Err(ApplyError::Scan(ScanError::Cancelled))
    ));
    let kept = fs::metadata(&partial).unwrap().len();
    assert!(
        (4 * 1024 * 1024..RESUMABLE as u64).contains(&kept),
        "{kept}"
    );
    assert!(!pair.remote_directory.path().join("big").exists());

    pair.copy(&run).unwrap();
    assert_eq!(
        fs::read(pair.remote_directory.path().join("big")).unwrap(),
        pair.content
    );
    assert!(!partial.exists());
}

/// `resumable` on a server whose newest session a test can take away:
/// each writes its process id to the returned file.
fn resumable_on_a_stoppable_server() -> Option<(Resumable, PathBuf)> {
    let server = server()?;
    let remote_directory = tempfile::tempdir().unwrap();
    fs::create_dir(remote_directory.path().join(".foldover")).unwrap();
    let logs = tempfile::tempdir().unwrap();
    // Each session's process id stays its shell's through `exec`.
    let pid = logs.path().join("pid");
    let script = format!(
        "echo $$ > '{pid}'; exec '{server}' -d /",
        pid = pid.display(),
        server = server.display()
    );
    let remote = SftpEndpoint::spawn(
        Path::new("/bin/sh"),
        &[OsStr::new("-c"), OsStr::new(&script)],
        remote_directory.path().as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    Some((resumable_over(remote, remote_directory, logs), pid))
}

/// End the session that wrote its process id to `pid`, as a server
/// going away does.
fn stop_server(pid: &Path) {
    let id = fs::read_to_string(pid).unwrap();
    std::process::Command::new("kill")
        .args(["-9", id.trim()])
        .status()
        .unwrap();
}

/// Write `bytes` over `file` from `offset`, in place.
fn write_at(file: &Path, offset: usize, bytes: &[u8]) {
    use std::io::{Seek, SeekFrom, Write};

    let mut file = fs::File::options().write(true).open(file).unwrap();
    file.seek(SeekFrom::Start(offset as u64)).unwrap();
    file.write_all(bytes).unwrap();
}

/// A server that goes away during a copy stopped it, and the source did
/// not: the failure is the write's, and what the server kept stays for
/// the next copy, which finishes it over a new session.
#[test]
fn a_copy_the_server_broke_off_keeps_its_partial_and_fails_as_a_write() {
    let Some((pair, pid)) = resumable_on_a_stoppable_server() else {
        return;
    };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    let partial = pair.partial();

    let mut killed = false;
    let stopped = pair.copy_with(&pair.entry, &run, &mut || {
        let staged = fs::metadata(&partial).map_or(0, |staged| staged.len());
        if !killed && staged >= 4 * 1024 * 1024 {
            stop_server(&pid);
            killed = true;
        }
        ScanControl::Continue
    });
    assert!(
        matches!(stopped, Err(ApplyError::Write { .. })),
        "{stopped:?}"
    );
    let kept = fs::metadata(&partial).unwrap().len();
    assert!(
        (4 * 1024 * 1024..RESUMABLE as u64).contains(&kept),
        "{kept}"
    );

    pair.copy(&run).unwrap();
    assert_eq!(
        fs::read(pair.remote_directory.path().join("big")).unwrap(),
        pair.content
    );
    assert!(!partial.exists());
}

/// The next copy of a content takes up what a stopped one staged without
/// reading it, so a copy whose source changed while it was read keeps
/// nothing: it may have sent bytes of neither version. Here the file
/// then holds the planned content again, as a duplicate of it elsewhere
/// in the folder would.
#[test]
fn a_copy_whose_source_changed_keeps_no_partial_for_the_next() {
    const MIB: usize = 1024 * 1024;
    // Well past what the copy has read once 4 MiB reached the server.
    const EDITED: std::ops::Range<usize> = 12 * MIB..13 * MIB;

    let Some(pair) = resumable() else { return };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    let partial = pair.partial();
    let big = pair.local_directory.path().join("big");
    let mut changed = false;
    let stopped = pair.copy_with(&pair.entry, &run, &mut || {
        let staged = fs::metadata(&partial).map_or(0, |staged| staged.len());
        if !changed && staged >= 4 * MIB as u64 {
            write_at(&big, EDITED.start, &vec![0xa5; EDITED.len()]);
            changed = true;
        }
        ScanControl::Continue
    });
    assert!(
        matches!(stopped, Err(ApplyError::SourceChanged(_))),
        "{stopped:?}"
    );
    assert!(!partial.exists());

    write_at(&big, EDITED.start, &pair.content[EDITED]);
    let here = pair
        .local
        .observe_from(
            PairOptions::default().metadata(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let entry = &here.entries()[&path(b"big")];
    assert_eq!(entry.version().content(), pair.entry.version().content());
    pair.copy_with(entry, &run, &mut proceed).unwrap();
    assert_eq!(
        fs::read(pair.remote_directory.path().join("big")).unwrap(),
        pair.content
    );
}

/// A copy that stops before its read ends, here because the server went
/// away, never reaches the check that follows the read. Its source was
/// written to meanwhile, so what it staged holds bytes of neither
/// version. The file then holds the planned content again: its copy must
/// not continue from what the stopped one staged.
#[test]
fn a_stopped_copy_is_not_continued_once_its_source_was_written() {
    const MIB: usize = 1024 * 1024;
    // Past what the copy has read once 4 MiB reached the server, and
    // before what it has sent once 16 MiB did.
    const EDITED: std::ops::Range<usize> = 12 * MIB..13 * MIB;

    let Some((pair, pid)) = resumable_on_a_stoppable_server() else {
        return;
    };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    let partial = pair.partial();
    let big = pair.local_directory.path().join("big");
    let modified = fs::metadata(&big).unwrap().modified().unwrap();

    let (mut changed, mut killed) = (false, false);
    let stopped = pair.copy_with(&pair.entry, &run, &mut || {
        let staged = fs::metadata(&partial).map_or(0, |staged| staged.len());
        if !changed && staged >= 4 * MIB as u64 {
            write_at(&big, EDITED.start, &vec![0xa5; EDITED.len()]);
            changed = true;
        }
        if !killed && staged >= 16 * MIB as u64 {
            stop_server(&pid);
            killed = true;
        }
        ScanControl::Continue
    });
    assert!(
        matches!(stopped, Err(ApplyError::Write { .. })),
        "{stopped:?}"
    );
    let staged = fs::read(&partial).unwrap();
    assert!(staged.len() >= 16 * MIB, "{}", staged.len());
    assert_eq!(
        staged[EDITED],
        vec![0xa5; EDITED.len()],
        "the stopped copy sent what was written under it"
    );

    // The content, size, modification time and inode the stopped copy
    // began with: only the change time tells that the file was written.
    write_at(&big, EDITED.start, &pair.content[EDITED]);
    fs::File::options()
        .write(true)
        .open(&big)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let entry = pair.observed();
    assert_eq!(entry.version(), pair.entry.version());
    pair.copy_with(&entry, &run, &mut proceed).unwrap();
    let placed = fs::read(pair.remote_directory.path().join("big")).unwrap();
    assert!(
        placed == pair.content,
        "the copy continued from what the stopped one staged"
    );
    assert!(
        partial.exists(),
        "the stopped copy's partial waits to be pruned"
    );
}

/// A file modified within what its timestamps resolve could be written
/// again unseen, so its copy stages beside the destination and leaves
/// nothing for a later one to continue. Its change time is an hour old
/// by the fixture's clock: the modification time alone is recent.
#[test]
fn a_file_modified_moments_ago_stages_beside_its_destination() {
    let Some(pair) = resumable() else { return };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    fs::File::options()
        .write(true)
        .open(pair.local_directory.path().join("big"))
        .unwrap()
        .set_modified(pair.later - Duration::from_secs(1))
        .unwrap();
    pair.copy_with(&pair.observed(), &run, &mut proceed)
        .unwrap();
    assert!(
        !pair
            .remote_directory
            .path()
            .join(".foldover/partial")
            .exists()
    );
    let placed = fs::read(pair.remote_directory.path().join("big")).unwrap();
    assert!(placed == pair.content);
}

/// A write that puts the modification time back shows in the change time
/// alone, and a clock in coarse ticks gives another such write within the
/// tick the same one. So a file changed moments ago stages beside its
/// destination too, however old its modification time: here a copy
/// begins a second after the fixture wrote the file and set that back a
/// minute.
#[test]
fn a_file_changed_moments_ago_stages_beside_its_destination() {
    use std::os::unix::fs::MetadataExt;

    let Some(pair) = resumable() else { return };
    let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), PairOptions::default());
    let stat = fs::metadata(pair.local_directory.path().join("big")).unwrap();
    let changed = UNIX_EPOCH + Duration::new(stat.ctime() as u64, stat.ctime_nsec() as u32);
    let modified = stat.modified().unwrap();
    assert!(changed > modified + Duration::from_secs(30));
    pair.copy_at(
        changed + Duration::from_secs(1),
        &pair.entry,
        &run,
        &mut proceed,
    )
    .unwrap();
    assert!(
        !pair
            .remote_directory
            .path()
            .join(".foldover/partial")
            .exists()
    );
    let placed = fs::read(pair.remote_directory.path().join("big")).unwrap();
    assert!(placed == pair.content);
}

/// Partials follow the archive's retention.
#[test]
fn stale_partials_on_a_server_are_pruned_with_the_archive() {
    let Some(pair) = resumable() else { return };
    let partials = pair.remote_directory.path().join(".foldover/partial");
    fs::create_dir(&partials).unwrap();
    let stale = pair.partial();
    let fresh = partials.join(format!("{}-{}", "0".repeat(64), "0".repeat(32)));
    let unrelated = partials.join("operator-notes");
    let malformed = partials.join(format!("{}-{}", "0".repeat(64), "g".repeat(32)));
    let probe = partials.join(String::from_utf8(temporary_name()).unwrap());
    let notes = partials.join(".foldover-tmp-operator-notes");
    let retention = Duration::from_secs(30 * 24 * 60 * 60);
    fs::write(&fresh, b"new").unwrap();
    for file in [&stale, &unrelated, &malformed, &probe, &notes] {
        fs::write(file, b"old").unwrap();
        fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - retention - Duration::from_secs(60))
            .unwrap();
    }
    let Endpoint::Sftp(remote) = &pair.remote else {
        unreachable!()
    };
    remote
        .prune_archive(
            retention,
            SystemTime::now(),
            crate::Pruning::Everyone,
            &mut proceed,
        )
        .unwrap();
    assert!(!stale.exists());
    assert!(fresh.exists());
    assert!(unrelated.exists());
    assert!(malformed.exists());
    assert!(!probe.exists());
    assert!(notes.exists());
}
