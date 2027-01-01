//! Small files share round trips: what goes out together, and that an
//! answer the shortcut does not expect ends as the step-by-step way would.

use std::os::unix::fs::PermissionsExt;

use foldover_types::EntryContent;
use foldover_types::Propagation::{Ignore, Sync};

use super::*;

const SSH_FXP_CLOSE: u64 = 4;
const SSH_FXP_READ: u64 = 5;
const SSH_FXP_SETSTAT: u64 = 9;

/// The real `sftp-server` behind a filter that disturbs one thing, as the
/// first argument says:
///
/// - `refuse KIND`: requests of this kind reach the server, but their
///   answers say they failed;
/// - `round`: modification times are set to even seconds, as on FAT;
/// - `short`: no READ returns more than three bytes;
/// - `early`: a stat sent behind a write or a rename is taken before it;
/// - `touch`: opening a file named `grows` or `rewritten` for reading
///   first appends to it or rewrites it in the same length.
const ODD_SERVER: &str = r#"
import os, struct, subprocess, sys, threading

mode, argument = sys.argv[1:3]
child = subprocess.Popen(sys.argv[3:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
refused = set()
held = []


def packet(stream):
    head = stream.read(4)
    if len(head) < 4:
        return None
    return bytearray(stream.read(struct.unpack(">I", head)[0]))


def touch(body):
    size = struct.unpack(">I", body[5:9])[0]
    path = bytes(body[9 : 9 + size])
    if struct.unpack(">I", body[9 + size : 13 + size])[0] != 1:
        return
    if path.endswith(b"/grows"):
        with open(path, "ab") as file:
            file.write(b"+")
    if path.endswith(b"/rewritten"):
        with open(path, "r+b") as file:
            file.write(b"X")


def requests():
    while (body := packet(sys.stdin.buffer)) is not None:
        kind = body[0]
        if mode == "refuse" and kind == int(argument):
            refused.add(bytes(body[1:5]))
        elif mode == "round" and kind == 9:  # SSH_FXP_SETSTAT, times last
            body[-4:] = struct.pack(">I", struct.unpack(">I", body[-4:])[0] & ~1)
        elif mode == "short" and kind == 5:  # SSH_FXP_READ, length last
            body[-4:] = struct.pack(">I", min(3, struct.unpack(">I", body[-4:])[0]))
        elif mode == "touch" and kind == 3:  # SSH_FXP_OPEN
            touch(body)
        if mode == "early" and (held or kind in (6, 18)):  # WRITE, RENAME
            held.append(body)
            if kind != 7:  # SSH_FXP_LSTAT
                continue
            bodies = [held.pop(), *held]
            held.clear()
        else:
            bodies = [body]
        for body in bodies:
            child.stdin.write(struct.pack(">I", len(body)) + body)
        child.stdin.flush()
    child.stdin.close()


threading.Thread(target=requests, daemon=True).start()

while (body := packet(child.stdout)) is not None:
    if bytes(body[1:5]) in refused:
        body = b"\x65" + body[1:5] + struct.pack(">III", 4, 0, 0)
    sys.stdout.buffer.write(struct.pack(">I", len(body)) + body)
    sys.stdout.buffer.flush()
"#;

fn odd(directory: &Path, mode: &str, argument: &str) -> Option<SftpEndpoint> {
    let given = [OsStr::new(mode), OsStr::new(argument)];
    proxy_given(directory, ODD_SERVER, &given, mode)
}

/// `counted`, answering late enough that whatever is sent without waiting
/// for an answer arrives before it.
fn slow(directory: &Path, log: &Path) -> Option<SftpEndpoint> {
    let server = server()?;
    let relay = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../perf/sftp-relay.py");
    let arguments = [
        OsStr::new("-u"),
        relay.as_os_str(),
        OsStr::new("--log"),
        log.as_os_str(),
        OsStr::new("--delay-ms"),
        OsStr::new("60"),
        OsStr::new("--"),
        server.as_os_str(),
        // Modes are then right from the start, whatever the test runner's.
        OsStr::new("-u"),
        OsStr::new("022"),
        OsStr::new("-d"),
        OsStr::new("/"),
    ];
    let root = directory.as_os_str().as_encoded_bytes();
    Some(SftpEndpoint::spawn(Path::new("python3"), &arguments, root).unwrap())
}

/// Requests that went out while their session awaited no answer: each
/// starts a round trip. `kinds` limits it to those starting with one.
fn round_trips(log: &Path, kinds: &[u64]) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["event"] == "request" && event["outstanding"] == 1)
        .filter(|event| kinds.is_empty() || kinds.contains(&event["kind"].as_u64().unwrap()))
        .count()
}

fn observe(endpoint: &Endpoint, policy: MetadataPolicy) -> Observation {
    endpoint
        .observe_from(
            policy,
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap()
}

/// A local folder holding the file `name`, and what copies it.
struct Sender {
    directory: tempfile::TempDir,
    local: Endpoint,
    policy: MetadataPolicy,
}

impl Sender {
    fn new(policy: MetadataPolicy, mode: u32) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("name");
        fs::write(&file, b"content").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_001))
            .unwrap();
        let local = Endpoint::Local(LocalEndpoint::open(directory.path()).unwrap());
        Self {
            directory,
            local,
            policy,
        }
    }

    fn copy(&self, remote: &Endpoint, current: Expected<'_>) -> Result<crate::Written, ApplyError> {
        let options = PairOptions::default().with_metadata(self.policy);
        let run = RunScope::new(UNIX_EPOCH, crate::test_pair(), options);
        let name = path(b"name");
        let here = observe(&self.local, self.policy);
        remote.copy_written(
            &self.local,
            &name,
            &here.entries()[&name],
            current,
            &run,
            &mut proceed,
        )
    }
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The check of the destination goes with the temporary's creation, the
/// close, times and stat with the data, and the last stat with the rename.
#[test]
fn a_new_small_file_takes_three_round_trips() {
    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let log = logs.path().join("packets");
    let Some(remote) = slow(directory.path(), &log) else {
        return;
    };
    let remote = Endpoint::Sftp(remote);
    let sender = Sender::new(MetadataPolicy::new(Sync, Sync, Sync), 0o644);
    let before = round_trips(&log, &[]);
    let written = sender.copy(&remote, Expected::Absent).unwrap();
    assert_eq!(round_trips(&log, &[]) - before, 3);
    assert_eq!(requests(&log, SSH_FXP_SETSTAT), 1);
    assert_eq!(
        requests(&log, SSH_FXP_OPEN),
        requests(&log, SSH_FXP_CLOSE),
        "a handle stays open on the server"
    );
    let there = observe(&remote, sender.policy);
    let there = &there.entries()[&path(b"name")];
    assert_eq!(there.version(), written.version);
    assert_eq!(there.version(), written.observed.unwrap().version());
}

/// Two round trips read `SMALL_FILES` files of a folder.
#[test]
fn small_files_of_a_folder_are_read_together() {
    const GROUPS: usize = 2;
    let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let log = logs.path().join("packets");
    let files = GROUPS * SMALL_FILES;
    for file in 0..files {
        fs::write(directory.path().join(format!("{file}")), format!("{file}")).unwrap();
    }
    let Some(remote) = slow(directory.path(), &log) else {
        return;
    };
    let observed = observe(&Endpoint::Sftp(remote), PairOptions::default().metadata());
    assert_eq!(observed.entries().len(), files);
    assert_eq!(requests(&log, SSH_FXP_OPEN), files);
    assert_eq!(round_trips(&log, &[SSH_FXP_OPEN, SSH_FXP_READ]), 2 * GROUPS);
}

/// The write, the close behind it and the time are all refused late, when
/// the requests after them were already sent.
#[test]
fn a_refusal_anywhere_in_a_copy_places_nothing() {
    for refused in [SSH_FXP_WRITE, SSH_FXP_CLOSE, SSH_FXP_SETSTAT] {
        let directory = tempfile::tempdir().unwrap();
        let Some(remote) = odd(directory.path(), "refuse", &refused.to_string()) else {
            return;
        };
        let remote = Endpoint::Sftp(remote);
        let sender = Sender::new(MetadataPolicy::new(Sync, Sync, Sync), 0o644);
        let copied = sender.copy(&remote, Expected::Absent);
        assert!(
            matches!(copied, Err(ApplyError::Write { .. })),
            "{refused}: {copied:?}"
        );
        assert_eq!(names(directory.path()), [""; 0], "{refused}");
    }
}

/// Also on a server whose rename would replace it: the check before the
/// write decides, not the rename.
#[test]
fn a_file_that_appeared_meanwhile_is_kept() {
    for server in [sftp, replacing_rename] {
        let directory = tempfile::tempdir().unwrap();
        let Some(remote) = server(directory.path()) else {
            return;
        };
        let sender = Sender::new(PairOptions::default().metadata(), 0o644);
        let taken = directory.path().join("name");
        fs::write(&taken, b"somebody else's").unwrap();
        let copied = sender.copy(&Endpoint::Sftp(remote), Expected::Absent);
        assert!(
            matches!(copied, Err(ApplyError::DestinationChanged(_))),
            "{copied:?}"
        );
        assert_eq!(names(directory.path()), ["name"]);
        assert_eq!(fs::read(taken).unwrap(), b"somebody else's");
    }
}

/// A missing parent folder fails the copy; it is not mistaken for a free
/// path, and nothing is left elsewhere.
#[test]
fn a_copy_into_a_missing_folder_fails() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = sftp(directory.path()) else {
        return;
    };
    let staged = remote.stage_absent_on(&mut remote.session(), &path(b"gone/name"), 0o600);
    assert!(matches!(staged, Err(ApplyError::Write { .. })));
    assert_eq!(names(directory.path()), [""; 0]);
}

/// What the run records is what the server stored, also where that is not
/// what was asked for.
#[test]
fn a_rounded_time_is_recorded_as_stored() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = odd(directory.path(), "round", "") else {
        return;
    };
    let remote = Endpoint::Sftp(remote);
    let sender = Sender::new(MetadataPolicy::new(Sync, Sync, Sync), 0o644);
    let written = sender.copy(&remote, Expected::Absent).unwrap();
    let modified = fs::metadata(directory.path().join("name"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(modified, UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    assert_eq!(
        observe(&remote, sender.policy).entries()[&path(b"name")].version(),
        written.version
    );
}

/// A server that takes the stat before the requests sent ahead of it gives
/// no proof with it. The copy then asks again instead of recording a file
/// that is still empty or not in place.
#[test]
fn a_stat_taken_too_early_is_not_recorded() {
    for times in [Sync, Ignore] {
        let directory = tempfile::tempdir().unwrap();
        let Some(remote) = odd(directory.path(), "early", "") else {
            return;
        };
        let remote = Endpoint::Sftp(remote);
        let sender = Sender::new(MetadataPolicy::new(times, Sync, Ignore), 0o644);
        let written = sender.copy(&remote, Expected::Absent).unwrap();
        let there = observe(&remote, sender.policy);
        let there = &there.entries()[&path(b"name")];
        assert_eq!(there.version(), written.version);
        assert_eq!(written.observed.unwrap().size(), 7);
    }
}

/// A server's umask narrows the mode a file is created with; synced modes
/// and executable files still end up right.
#[test]
fn modes_survive_the_servers_umask() {
    for (permissions, sent, stored) in [
        (Sync, 0o664, 0o664),
        (Sync, 0o640, 0o640),
        (Ignore, 0o664, 0o640),
        (Ignore, 0o700, 0o750),
    ] {
        let (directory, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // `counted` runs its server with umask 027.
        let Some(remote) = counted(directory.path(), &logs.path().join("packets")) else {
            return;
        };
        let remote = Endpoint::Sftp(remote);
        let sender = Sender::new(MetadataPolicy::new(Sync, Sync, permissions), sent);
        let written = sender.copy(&remote, Expected::Absent).unwrap();
        let mode = fs::metadata(directory.path().join("name"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, stored, "{permissions:?} {sent:o}");
        assert_eq!(
            observe(&remote, sender.policy).entries()[&path(b"name")].version(),
            written.version
        );
    }
}

/// A replacement uses the same shortened write and keeps the old version.
#[test]
fn a_replaced_small_file_is_archived() {
    let directory = tempfile::tempdir().unwrap();
    let Some(remote) = remote(directory.path()) else {
        return;
    };
    let sender = Sender::new(PairOptions::default().metadata(), 0o644);
    let first = sender.copy(&remote, Expected::Absent).unwrap();
    fs::write(sender.directory.path().join("name"), b"newer").unwrap();
    let current = first.observed.unwrap();
    let second = sender.copy(&remote, Expected::Present(&current)).unwrap();
    assert_eq!(
        second.observed.expect("a placed file is listed").version(),
        second.version
    );
    assert_eq!(fs::read(directory.path().join("name")).unwrap(), b"newer");
    let archive = directory.path().join(".foldover/archive");
    let run = archive.join(&names(&archive)[0]);
    assert_eq!(fs::read(run.join("name")).unwrap(), b"content");
}

/// Sizes around the limit, links, names in either spelling and files that
/// cannot be opened, listed together with plain small files, are found as
/// they are; a server that returns less than was asked changes nothing.
#[test]
fn a_mixed_folder_is_observed_exactly() {
    let directory = tempfile::tempdir().unwrap();
    let limit = SMALL_FILE_BYTES as usize;
    for (name, size) in [
        ("empty", 0),
        ("one", 1),
        ("plain", 1000),
        ("e\u{301}clair", 7),
        ("limit", limit),
        ("over", limit + 1),
        ("larger", 3 * limit),
        ("z", 9),
    ] {
        let data: Vec<u8> = (0..size).map(|index| (index * 7) as u8).collect();
        fs::write(directory.path().join(name), &data).unwrap();
    }
    std::os::unix::fs::symlink("plain", directory.path().join("link")).unwrap();
    let policy = PairOptions::default().metadata();
    let contents = |observed: &Observation| -> BTreeMap<SyncPath, EntryContent> {
        let versions = observed.versions();
        versions
            .iter()
            .map(|(path, version)| (path.clone(), version.content()))
            .collect()
    };
    let local = Endpoint::Local(LocalEndpoint::open(directory.path()).unwrap());
    let expected = contents(&observe(&local, policy));
    assert_eq!(expected.len(), 9);
    let locked = directory.path().join("locked");
    fs::write(&locked, b"secret").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();

    // Privileged test runners may read mode-000 files. Compare with the
    // same user's local view when the permissions cannot deny the read.
    let (expected, unavailable) = if fs::File::open(&locked).is_ok() {
        (contents(&observe(&local, policy)), Vec::new())
    } else {
        (expected, vec![path(b"locked")])
    };
    let servers = [sftp(directory.path()), odd(directory.path(), "short", "")];
    for remote in servers.into_iter().flatten() {
        let observed = observe(&Endpoint::Sftp(remote), policy);
        assert_eq!(contents(&observed), expected);
        assert_eq!(observed.unavailable(), unavailable);
    }
}

/// A file written between its listing and its read is reported as changed,
/// and only that one: whether it grew or kept its size, and whether it is
/// read with others or alone.
#[test]
fn a_file_changed_during_the_scan_is_left_out_alone() {
    for changed in ["grows", "rewritten"] {
        for others in [&["first", "last"][..], &[]] {
            let directory = tempfile::tempdir().unwrap();
            for name in others.iter().chain([&changed]) {
                fs::write(directory.path().join(name), b"content").unwrap();
                modified_at(directory.path(), name, -60);
            }
            let Some(remote) = odd(directory.path(), "touch", "") else {
                return;
            };
            let observed = observe(&Endpoint::Sftp(remote), PairOptions::default().metadata());
            let expected: Vec<_> = others.iter().map(|name| path(name.as_bytes())).collect();
            assert!(observed.entries().keys().eq(&expected), "{changed}");
            assert_eq!(observed.unavailable(), &[path(changed.as_bytes())]);
        }
    }
}

/// A lost connection ends the scan at once, as it does for a file read
/// alone. What was not read must not look like files that are gone, and
/// the group's files must not wait for a server that stays away.
#[test]
fn a_connection_lost_while_reading_ends_the_scan() {
    const ONCE: &str = r#"
import os, struct, subprocess, sys, threading
with open(sys.argv[1], "x"):  # Fails from the second connection on.
    pass
child = subprocess.Popen(sys.argv[2:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
def requests():
    stream = sys.stdin.buffer
    while len(head := stream.read(4)) == 4:
        body = stream.read(struct.unpack(">I", head)[0])
        if body[0] == 5:  # SSH_FXP_READ
            child.kill()
            os._exit(1)
        child.stdin.write(head + body)
        child.stdin.flush()
threading.Thread(target=requests, daemon=True).start()
while chunk := os.read(child.stdout.fileno(), 65536):
    os.write(1, chunk)
"#;
    let (directory, used) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let used = used.path().join("used");
    for name in ["a", "b", "c"] {
        fs::write(directory.path().join(name), b"content").unwrap();
    }
    let Some(remote) = proxy_given(directory.path(), ONCE, &[used.as_os_str()], "once") else {
        return;
    };
    let started = std::time::Instant::now();
    let observed = remote.observe_from(
        PairOptions::default().metadata(),
        &Filter::none(),
        &BTreeMap::new(),
        // Only a scan that waits for the server lives to see this.
        &mut || match started.elapsed() < Duration::from_secs(20) {
            true => ScanControl::Continue,
            false => ScanControl::Cancel,
        },
    );
    assert!(
        matches!(&observed, Err(ScanError::Io { source, .. })
            if connection_lost(source.kind())),
        "{observed:?}"
    );
}
