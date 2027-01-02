//! Against OpenSSH's `sftp-server` on standard streams: no SSH or keys
//! needed. Skipped where the server is not installed. Scripted protocol
//! tests run against a fake server on a socketpair instead.

use std::ffi::OsStr;
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use super::*;

/// `FOLDOVER_SFTP_SERVER`, or where macOS and Linux distributions put it.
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

fn session(directory: &Path) -> Option<Session> {
    let Some(server) = server() else {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return None;
    };
    Some(Session::spawn(&server, &[OsStr::new("-d"), directory.as_os_str()]).unwrap())
}

#[test]
fn bounded_directory_reads_leave_the_session_usable() {
    let directory = tempfile::tempdir().unwrap();
    let Some(mut session) = session(directory.path()) else {
        return;
    };
    fs::write(directory.path().join("first"), b"a").unwrap();
    fs::write(directory.path().join("second"), b"b").unwrap();
    for (entries, bytes) in [(1, 100), (2, 10), (0, 0)] {
        assert_eq!(
            session
                .read_dir_bounded(b".", entries, bytes)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(session.lstat(b"first").unwrap().size, Some(1));
    }
    assert_eq!(session.read_dir_bounded(b".", 2, 11).unwrap().len(), 2);
}

#[test]
fn files_stream_both_ways_and_renames_never_replace_by_default() {
    let directory = tempfile::tempdir().unwrap();
    let Some(mut session) = session(directory.path()) else {
        return;
    };
    // Larger than a window of chunks, and not a multiple of one.
    let data: Vec<u8> = (0..(WINDOW * CHUNK * 2 + 1234))
        .map(|index| index as u8)
        .collect();
    fs::write(directory.path().join("big"), &data).unwrap();
    fs::create_dir(directory.path().join("dir")).unwrap();
    symlink("big", directory.path().join("link")).unwrap();

    let mut names: Vec<_> = session
        .read_dir(b".")
        .unwrap()
        .into_iter()
        .map(|(name, attributes)| (name, attributes.kind()))
        .collect();
    names.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        names,
        [
            (b"big".to_vec(), FileKind::File),
            (b"dir".to_vec(), FileKind::Directory),
            (b"link".to_vec(), FileKind::Symlink),
        ]
    );
    assert_eq!(session.lstat(b"big").unwrap().size, Some(data.len() as u64));
    assert_eq!(session.read_link(b"link").unwrap(), b"big");

    let handle = session.open_read(b"big").unwrap();
    let mut read = Vec::new();
    session
        .read_all(&handle, &mut |chunk| {
            read.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
    session.close(handle).unwrap();
    assert!(read == data);

    // A resumed copy reads only the rest.
    let handle = session.open_read(b"big").unwrap();
    let from = data.len() as u64 / 3 + 7;
    let mut rest = Vec::new();
    session
        .read_from(&handle, from, &mut |chunk| {
            rest.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
    session.close(handle).unwrap();
    assert!(rest == data[from as usize..]);

    let handle = session.create_new(b"copy", 0o600).unwrap();
    assert_eq!(
        session.write_all(&handle, &mut data.as_slice()).unwrap(),
        data.len() as u64
    );
    let modified = 1_700_000_000;
    session
        .set_handle_attributes(
            &handle,
            &Attributes {
                times: Some((modified, modified)),
                ..Attributes::default()
            },
        )
        .unwrap();
    let synced = session.sync(&handle);
    assert!(synced.is_ok() || synced.unwrap_err().kind() == io::ErrorKind::Unsupported);
    session.close(handle).unwrap();
    assert!(fs::read(directory.path().join("copy")).unwrap() == data);
    let copied = session.lstat(b"copy").unwrap();
    assert_eq!(copied.modified(), Some(modified));
    assert_eq!(copied.permissions.map(|mode| mode & 0o777), Some(0o600));
    assert!(session.create_new(b"copy", 0o600).is_err());

    assert!(session.rename(b"copy", b"big").is_err());
    session.rename_replacing(b"copy", b"big").unwrap();
    assert!(fs::read(directory.path().join("big")).unwrap() == data);

    session.make_directory(b"dir/new", 0o700).unwrap();
    session.symlink(b"../big", b"dir/new/up").unwrap();
    assert_eq!(
        fs::read_link(directory.path().join("dir/new/up")).unwrap(),
        PathBuf::from("../big")
    );
    assert!(session.remove_directory(b"dir/new").is_err());
    session.remove_file(b"dir/new/up").unwrap();
    session.remove_directory(b"dir/new").unwrap();
    assert_eq!(
        session.lstat(b"missing").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(session.available_space(b".").unwrap() > 0);
    assert!(session.real_path(b".").unwrap().starts_with(b"/"));

    fs::set_permissions(
        directory.path().join("dir"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let denied = session.read_dir(b"dir");
    fs::set_permissions(
        directory.path().join("dir"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    if fs::read_dir(directory.path().join("dir")).is_ok() && denied.is_ok() {
        return; // Superusers read anything.
    }
    assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn connection_failures_say_why() {
    let error = Session::connect(&SshTarget {
        host: "-oProxyCommand=evil".into(),
        user: None,
        port: None,
    })
    .err()
    .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

/// Short deadlines keep stall tests quick; healthy replies arrive in
/// milliseconds.
fn quick() -> Options {
    Options {
        connect_timeout: Duration::from_secs(2),
        io_timeout: Duration::from_secs(2),
    }
}

/// Deadlines for tests where nothing should arrive at all.
fn snappy() -> Options {
    Options {
        connect_timeout: Duration::from_millis(500),
        io_timeout: Duration::from_millis(500),
    }
}

/// A scripted SFTP server on the far end of a socketpair. The stream is
/// blocking; scripts end quietly by returning when `request` sees EOF.
struct Fake {
    stream: UnixStream,
}

impl Fake {
    /// The next request as (kind, id, fields after the id), or `None`
    /// once the session is gone.
    fn request(&mut self) -> Option<(u8, u32, Vec<u8>)> {
        let mut length = [0; 4];
        self.stream.read_exact(&mut length).ok()?;
        let length = u32::from_be_bytes(length) as usize;
        if length > MAX_PACKET {
            return None;
        }
        let mut body = vec![0; length];
        self.stream.read_exact(&mut body).ok()?;
        let mut reader = Reader::new(&body);
        let kind = reader.u8().ok()?;
        let id = reader.u32().ok()?;
        Some((kind, id, body[5..].to_vec()))
    }

    fn send(&mut self, packet: Vec<u8>) {
        let _ = self.stream.write_all(&packet);
    }

    /// The version handshake every session opens with.
    fn handshake(&mut self) {
        let (kind, version, _) = self.request().expect("init packet");
        assert_eq!(kind, wire::INIT);
        assert_eq!(version, PROTOCOL_VERSION);
        self.send(Writer::new(wire::VERSION, PROTOCOL_VERSION).finish());
    }

    fn status(&mut self, id: u32, code: u32) {
        self.send(
            Writer::new(wire::STATUS, id)
                .u32(code)
                .bytes(b"scripted")
                .bytes(b"en")
                .finish(),
        );
    }

    fn data(&mut self, id: u32, data: &[u8]) {
        self.send(Writer::new(wire::DATA, id).bytes(data).finish());
    }

    fn attrs(&mut self, id: u32) {
        self.send(
            Writer::new(wire::ATTRS, id)
                .attributes(&Attributes::default())
                .finish(),
        );
    }

    /// Answer requests until the session drops.
    fn serve(&mut self, mut answer: impl FnMut(&mut Self, u8, u32, &[u8])) {
        while let Some((kind, id, body)) = self.request() {
            answer(self, kind, id, &body);
        }
    }
}

fn file(stream: UnixStream) -> File {
    File::from(OwnedFd::from(stream))
}

/// A session on a socketpair to a scripted server thread.
fn fixture(options: Options, script: impl FnOnce(Fake) + Send + 'static) -> Session {
    let (client, server) = UnixStream::pair().unwrap();
    thread::spawn(move || script(Fake { stream: server }));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let input = client.try_clone().unwrap();
    Session::over(file(input), file(client), errors, options, None).unwrap()
}

#[test]
fn read_finish_sends_close_and_stat_before_waiting_and_routes_reversed_replies() {
    let mut session = fixture(snappy(), |mut server| {
        server.handshake();
        let Some((close, close_id, _)) = server.request() else {
            return;
        };
        assert_eq!(close, wire::CLOSE);
        // Waiting for CLOSE here would time out: both requests must be in flight.
        let Some((stat, stat_id, fields)) = server.request() else {
            return;
        };
        assert_eq!(stat, wire::LSTAT);
        assert_eq!(Reader::new(&fields).bytes().unwrap(), b"file");
        server.attrs(stat_id);
        server.status(close_id, wire::STATUS_OK);
        server.serve(|server, kind, id, _| {
            assert_eq!(kind, wire::LSTAT);
            server.attrs(id);
        });
    });
    session
        .close_read_and_lstat(Handle(b"read".to_vec()), b"file")
        .unwrap();
    session.lstat(b"next").unwrap();
    assert!(session.alive());
}

#[test]
fn read_finish_drains_close_refusals_and_stat_errors_before_reuse() {
    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        let (_, close_id, _) = server.request().unwrap();
        let (_, stat_id, _) = server.request().unwrap();
        server.status(stat_id, wire::STATUS_NO_SUCH_FILE);
        server.status(close_id, wire::STATUS_PERMISSION_DENIED);
        server.serve(|server, _, id, _| server.attrs(id));
    });
    let error = session
        .close_read_and_lstat(Handle(b"read".to_vec()), b"gone")
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    session.lstat(b"next").unwrap();

    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        let (_, close_id, _) = server.request().unwrap();
        let (_, stat_id, _) = server.request().unwrap();
        server.status(close_id, wire::STATUS_PERMISSION_DENIED);
        server.attrs(stat_id);
        server.serve(|server, _, id, _| server.attrs(id));
    });
    session
        .close_read_and_lstat(Handle(b"read".to_vec()), b"file")
        .unwrap();
    session.lstat(b"next").unwrap();
}

#[test]
fn read_finish_discards_a_session_with_an_unanswered_close() {
    let mut session = fixture(snappy(), |mut server| {
        server.handshake();
        if server.request().is_none() {
            return;
        }
        let Some((_, stat_id, _)) = server.request() else {
            return;
        };
        server.attrs(stat_id);
        // Keep the connection open without answering CLOSE until the client drops it.
        while server.request().is_some() {}
    });
    assert!(
        session
            .close_read_and_lstat(Handle(b"read".to_vec()), b"file")
            .is_err()
    );
    assert!(!session.alive());
    assert!(session.lstat(b"next").is_err());
}

#[derive(Default)]
struct ReadTrace {
    requests: Vec<(u64, usize)>,
    bytes: usize,
}

/// Count actual framed requests, not calls into the client. Short replies
/// emulate servers that return less than the requested chunk before EOF.
fn counted_reads(size: usize, reply_limit: usize) -> (Session, Arc<Mutex<ReadTrace>>) {
    let trace = Arc::new(Mutex::new(ReadTrace::default()));
    let kept = Arc::clone(&trace);
    let session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, fields| match kind {
            wire::READ => {
                let mut fields = Reader::new(fields);
                fields.bytes().unwrap();
                let offset = fields.u64().unwrap();
                let requested = fields.u32().unwrap() as usize;
                let count = size
                    .saturating_sub(offset as usize)
                    .min(requested)
                    .min(reply_limit);
                {
                    let mut trace = kept.lock().unwrap();
                    trace.requests.push((offset, requested));
                    trace.bytes += count;
                }
                if count == 0 {
                    server.status(id, wire::STATUS_EOF);
                } else {
                    let data: Vec<_> = (0..count).map(|i| (offset as usize + i) as u8).collect();
                    server.data(id, &data);
                }
            }
            wire::LSTAT => server.attrs(id),
            _ => panic!("unexpected request {kind}"),
        });
    });
    (session, trace)
}

#[test]
fn known_length_read_packet_budget() {
    for size in [0, 1, 1024, CHUNK, CHUNK + 1, WINDOW * CHUNK] {
        for from in [0, size / 3, size] {
            let (mut session, trace) = counted_reads(size, CHUNK);
            let mut content = Vec::new();
            session
                .read_from_bounded(
                    &Handle(vec![1]),
                    from as u64,
                    (size - from) as u64,
                    &mut |chunk| {
                        content.extend_from_slice(chunk);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(content, (from..size).map(|i| i as u8).collect::<Vec<_>>());
            let trace = trace.lock().unwrap();
            assert!(
                trace.requests.len() <= (size - from).div_ceil(CHUNK) + 1,
                "size {size}, from {from}: {} READs",
                trace.requests.len()
            );
        }
    }
}

#[test]
fn bounded_reads_recover_short_data_and_report_growth() {
    for (size, bound) in [(CHUNK + 9, CHUNK + 9), (7, 3), (3, 7)] {
        let (mut session, _) = counted_reads(size, 997);
        let mut content = Vec::new();
        let result = session.read_from_bounded(&Handle(vec![1]), 0, bound as u64, &mut |chunk| {
            content.extend_from_slice(chunk);
            Ok(())
        });
        if size > bound {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        } else {
            result.unwrap();
        }
        assert_eq!(
            content,
            (0..size.min(bound + 1))
                .map(|i| i as u8)
                .collect::<Vec<_>>()
        );
        session.lstat(b"later").unwrap();
    }
}

#[test]
fn bounded_read_sink_failure_drains_reordered_replies() {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let (kind, id, _) = server.request().unwrap();
            assert_eq!(kind, wire::READ);
            ids.push(id);
        }
        for id in ids.into_iter().rev() {
            server.data(id, &vec![0; CHUNK]);
        }
        server.serve(|server, kind, id, _| {
            assert_eq!(kind, wire::LSTAT);
            server.attrs(id);
        });
    });
    let error = session
        .read_from_bounded(&Handle(vec![1]), 0, (3 * CHUNK) as u64, &mut |_| {
            Err(io::Error::other("cancelled"))
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "cancelled");
    session.lstat(b"later").unwrap();
}

#[test]
fn bounded_reads_reject_invalid_data_and_ranges() {
    for data in [b"".as_slice(), b"too long"] {
        let mut session = fixture(quick(), move |mut server| {
            server.handshake();
            server.serve(|server, kind, id, _| match kind {
                wire::READ => server.data(id, data),
                wire::LSTAT => server.attrs(id),
                _ => panic!("unexpected request"),
            });
        });
        assert_eq!(
            session
                .read_from_bounded(&Handle(vec![1]), 0, 1, &mut |_| Ok(()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            session
                .read_from_bounded(&Handle(vec![1]), u64::MAX, 1, &mut |_| Ok(()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        session.lstat(b"later").unwrap();
    }
}

#[test]
fn an_access_probe_reads_one_batch_and_closes_the_handle() {
    let reads = Arc::new(Mutex::new(0));
    let kept = Arc::clone(&reads);
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| match kind {
            wire::OPENDIR => server.send(Writer::new(wire::HANDLE, id).bytes(b"dir").finish()),
            wire::READDIR => {
                *kept.lock().unwrap() += 1;
                // A nonempty result must not cause the access probe to keep
                // enumerating. A malformed NAME still fails parsing.
                server.send(
                    Writer::new(wire::NAME, id)
                        .u32(1)
                        .bytes(b"name")
                        .bytes(b"name")
                        .attributes(&Attributes::default())
                        .finish(),
                );
            }
            wire::CLOSE => server.status(id, wire::STATUS_OK),
            wire::LSTAT => server.attrs(id),
            _ => panic!("unexpected request"),
        });
    });
    session.probe_directory(b".").unwrap();
    session.lstat(b"later").unwrap();
    assert_eq!(*reads.lock().unwrap(), 1);
}

/// A failed sink must not leave the window's pending answers to be
/// mistaken for the next request's reply.
#[test]
fn read_failure_keeps_wire_aligned() {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        let mut ids = Vec::new();
        for _ in 0..WINDOW {
            let (kind, id, _) = server.request().expect("read request");
            assert_eq!(kind, wire::READ);
            ids.push(id);
        }
        for (index, id) in ids.iter().enumerate() {
            server.data(*id, &vec![index as u8; CHUNK]);
        }
        server.serve(|server, kind, id, _| {
            if kind == wire::LSTAT {
                server.attrs(id);
            }
        });
    });
    let handle = Handle(vec![1]);
    let mut fed = 0;
    let error = session
        .read_all(&handle, &mut |chunk| {
            fed += chunk.len();
            if fed > CHUNK {
                return Err(io::Error::other("sink full"));
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "sink full");
    session.lstat(b"later").unwrap();
}

/// A failed producer must drain the writes already in flight.
#[test]
fn write_failure_keeps_wire_aligned() {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| match kind {
            wire::WRITE => server.status(id, wire::STATUS_OK),
            wire::LSTAT => server.attrs(id),
            _ => {}
        });
    });
    let handle = Handle(vec![1]);
    let error = session
        .write_chunks(&handle, |sink| {
            for _ in 0..3 {
                sink(&vec![7u8; CHUNK])?;
            }
            Err(io::Error::other("producer broke"))
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "producer broke");
    session.lstat(b"later").unwrap();
}

/// A refused write leaves the rest of the window unanswered; the
/// session must still stay aligned.
#[test]
fn failed_write_keeps_wire_aligned() {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| match kind {
            wire::WRITE => server.status(id, wire::STATUS_PERMISSION_DENIED),
            wire::LSTAT => server.attrs(id),
            _ => {}
        });
    });
    let handle = Handle(vec![1]);
    let error = session
        .write_chunks(&handle, |sink| {
            for _ in 0..WINDOW + 5 {
                sink(&vec![9u8; CHUNK])?;
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    session.lstat(b"later").unwrap();
}

/// Replies may arrive out of request order; each must still be matched
/// to its request.
#[test]
fn reordered_replies_still_match_their_requests() {
    let content: Vec<u8> = (0..WINDOW * CHUNK).map(|index| index as u8).collect();
    let scripted = content.clone();
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        let mut ids = Vec::new();
        for _ in 0..WINDOW {
            let (kind, id, _) = server.request().expect("read request");
            assert_eq!(kind, wire::READ);
            ids.push(id);
        }
        // Answer the window in reverse: the first request is answered last.
        for (index, id) in ids.iter().enumerate().rev() {
            let chunk = &scripted[index * CHUNK..(index + 1) * CHUNK];
            server.data(*id, chunk);
        }
        server.serve(|server, kind, id, _| {
            if kind == wire::READ {
                server.status(id, wire::STATUS_EOF);
            }
        });
    });
    let handle = Handle(vec![1]);
    let mut read = Vec::new();
    session
        .read_all(&handle, &mut |chunk| {
            read.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
    assert_eq!(read, content);
}

/// A server that answers reads with empty DATA packets forever must be
/// stopped, not looped on.
#[test]
fn empty_data_is_not_progress() {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| match kind {
            wire::READ => server.data(id, b""),
            wire::LSTAT => server.attrs(id),
            _ => {}
        });
    });
    let handle = Handle(vec![1]);
    let error = session.read_all(&handle, &mut |_| Ok(())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    session.lstat(b"later").unwrap();
}

/// Replies for other in-flight requests may arrive slowly, each inside
/// the packet deadline; the wait for the requested answer still shares
/// one budget instead of resetting it per routed packet.
#[test]
fn slowly_reordered_replies_share_one_deadline() {
    let options = Options {
        connect_timeout: Duration::from_secs(2),
        io_timeout: Duration::from_millis(600),
    };
    let mut session = fixture(options, move |mut server| {
        server.handshake();
        let mut ids = Vec::new();
        for _ in 0..WINDOW {
            let (kind, id, _) = server.request().expect("read request");
            assert_eq!(kind, wire::READ);
            ids.push(id);
        }
        // Each gap is under the packet deadline, but together they
        // exceed the wait for the first request's answer.
        for id in &ids[1..4] {
            thread::sleep(Duration::from_millis(450));
            server.data(*id, &vec![1u8; CHUNK]);
        }
        for index in [0usize].into_iter().chain(4..WINDOW) {
            server.data(ids[index], &vec![index as u8; CHUNK]);
        }
        server.serve(|server, kind, id, _| {
            if kind == wire::READ {
                server.status(id, wire::STATUS_EOF);
            }
        });
    });
    let handle = Handle(vec![1]);
    let error = session.read_all(&handle, &mut |_| Ok(())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        session.lstat(b"later").unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
}

/// Draining replies owed after an error shares one deadline too: a
/// server trickling them under the per-packet gap must not stretch the
/// cleanup to a whole window of timeouts. The operation's own error is
/// still the one reported; the session fails closed.
#[test]
fn a_slow_pending_drain_is_bounded() {
    let options = Options {
        connect_timeout: Duration::from_secs(2),
        io_timeout: Duration::from_millis(600),
    };
    let mut session = fixture(options, move |mut server| {
        server.handshake();
        let mut ids = Vec::new();
        for _ in 0..WINDOW {
            let (kind, id, _) = server.request().expect("read request");
            assert_eq!(kind, wire::READ);
            ids.push(id);
        }
        // Most of the window at once, then the last few each just
        // inside the packet deadline.
        for id in &ids[..WINDOW - 3] {
            server.data(*id, &vec![1u8; CHUNK]);
        }
        for id in &ids[WINDOW - 3..] {
            thread::sleep(Duration::from_millis(450));
            server.data(*id, &vec![1u8; CHUNK]);
        }
        server.serve(|server, kind, id, _| {
            if kind == wire::LSTAT {
                server.attrs(id);
            }
        });
    });
    let handle = Handle(vec![1]);
    let error = session
        .read_all(&handle, &mut |_| Err(io::Error::other("sink full")))
        .unwrap_err();
    assert_eq!(error.to_string(), "sink full");
    assert_eq!(
        session.lstat(b"later").unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
}

/// A reply for a request nobody sent means the wire is desynchronized;
/// the session must fail closed instead of trusting later answers.
#[test]
fn an_answer_for_no_request_fails_closed() {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        let Some((_, id, _)) = server.request() else {
            return;
        };
        server.attrs(id.wrapping_add(1000));
        while server.request().is_some() {}
    });
    assert_eq!(
        session.lstat(b"x").unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        session.lstat(b"x").unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
}

/// A server that never answers must fail within the io deadline, not
/// block the calling agent forever.
#[test]
fn silent_server_times_out_instead_of_blocking() {
    let mut session = fixture(snappy(), |mut server| {
        server.handshake();
        while server.request().is_some() {}
    });
    assert_eq!(
        session.lstat(b"x").unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(
        session.lstat(b"x").unwrap_err().kind(),
        io::ErrorKind::ConnectionAborted
    );
}

/// Half a frame then silence is still a stall.
#[test]
fn a_stalled_partial_frame_times_out() {
    let mut session = fixture(snappy(), |mut server| {
        server.handshake();
        if server.request().is_none() {
            return;
        }
        let _ = server.stream.write_all(&[0, 0]);
        while server.request().is_some() {}
    });
    assert_eq!(
        session.lstat(b"x").unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
}

/// A server that hangs up during the handshake, with ssh's complaint
/// collected: the message joins the failure once, not once for the read
/// that saw the hang-up and again for the handshake that made it.
#[test]
fn a_closed_connection_quotes_ssh_once() {
    let (client, mut server) = UnixStream::pair().unwrap();
    thread::spawn(move || {
        let mut buffer = [0; 1024];
        let _ = server.read(&mut buffer);
    });
    let printed = "ssh: connect to host nas.local port 22: Connection refused\r\n";
    let errors = Arc::new(Mutex::new(printed.as_bytes().to_vec()));
    let input = client.try_clone().unwrap();
    let error = Session::over(file(input), file(client), errors, quick(), None)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    assert_eq!(
        error.to_string(),
        "The SFTP connection closed: ssh: connect to host nas.local port 22: Connection refused"
    );
}

/// A peer that accepts the socket but never speaks must fail the
/// handshake within the connect deadline.
#[test]
fn handshake_deadline_bounds_connect() {
    let (client, mut server) = UnixStream::pair().unwrap();
    thread::spawn(move || {
        let mut buffer = [0; 1024];
        while server.read(&mut buffer).unwrap_or(0) > 0 {}
    });
    let errors = Arc::new(Mutex::new(Vec::new()));
    let input = client.try_clone().unwrap();
    let error = Session::over(file(input), file(client), errors, snappy(), None)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

/// A real copy: each chunk is read, observed and written before the
/// next request, so one session cannot deadlock against itself.
#[test]
fn copy_data_moves_exact_bytes_through_one_session() {
    let content: Vec<u8> = (0..CHUNK * 2 + 123).map(|index| index as u8).collect();
    let written = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&written);
    let scripted = content.clone();
    let length = content.len() as u64;
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, body| match kind {
            wire::READ => {
                let mut fields = Reader::new(body);
                fields.bytes().unwrap();
                let offset = fields.u64().unwrap();
                let wanted = fields.u32().unwrap() as usize;
                let offset = offset as usize;
                if offset >= scripted.len() {
                    server.status(id, wire::STATUS_EOF);
                } else {
                    let end = (offset + wanted).min(scripted.len());
                    server.data(id, &scripted[offset..end]);
                }
            }
            wire::WRITE => {
                let mut fields = Reader::new(body);
                fields.bytes().unwrap();
                let offset = fields.u64().unwrap() as usize;
                let data = fields.bytes().unwrap();
                let mut written = kept.lock().unwrap();
                let needed = offset + data.len();
                if written.len() < needed {
                    written.resize(needed, 0);
                }
                written[offset..needed].copy_from_slice(data);
                server.status(id, wire::STATUS_OK);
            }
            wire::LSTAT => server.attrs(id),
            _ => {}
        });
    });
    let source = Handle(vec![1]);
    let target = Handle(vec![2]);
    let mut observed = Vec::new();
    let copied = session
        .copy_data(&source, &target, length, &mut |chunk| {
            observed.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
    assert_eq!(copied, length);
    assert_eq!(observed, content);
    assert_eq!(*written.lock().unwrap(), content);
    session.lstat(b"later").unwrap();
}

/// An early end of the source, a zero-length answer or an oversized
/// answer each abort the copy instead of looping or padding.
#[test]
fn copy_data_reports_broken_answers() {
    // The source ends before the promised length.
    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| {
            if kind == wire::READ {
                server.status(id, wire::STATUS_EOF);
            }
        });
    });
    let source = Handle(vec![1]);
    let target = Handle(vec![2]);
    let error = session
        .copy_data(&source, &target, 10, &mut |_| Ok(()))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);

    // An empty DATA answer is not progress.
    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| {
            if kind == wire::READ {
                server.data(id, b"");
            }
        });
    });
    let error = session
        .copy_data(&source, &target, 10, &mut |_| Ok(()))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);

    // More data than requested is a protocol violation.
    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| {
            if kind == wire::READ {
                server.data(id, &vec![0; CHUNK + 1]);
            }
        });
    });
    let error = session
        .copy_data(&source, &target, 10, &mut |_| Ok(()))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);

    // A failing observer aborts the copy but keeps the wire aligned.
    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        server.serve(|server, kind, id, body| match kind {
            wire::READ => {
                let mut fields = Reader::new(body);
                fields.bytes().unwrap();
                fields.u64().unwrap();
                let wanted = fields.u32().unwrap() as usize;
                server.data(id, &vec![3u8; wanted]);
            }
            wire::LSTAT => server.attrs(id),
            _ => {}
        });
    });
    let error = session
        .copy_data(&source, &target, 10, &mut |_| {
            Err(io::Error::other("observer cancelled"))
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "observer cancelled");
    session.lstat(b"later").unwrap();
}

/// The real `sftp-server`, when present, copies through one session.
#[test]
fn copy_data_against_a_real_server() {
    let directory = tempfile::tempdir().unwrap();
    let Some(mut session) = session(directory.path()) else {
        return;
    };
    let data: Vec<u8> = (0..CHUNK * 3 + 77).map(|index| index as u8).collect();
    fs::write(directory.path().join("from"), &data).unwrap();
    let source = session.open_read(b"from").unwrap();
    let target = session.create_new(b"to", 0o600).unwrap();
    let mut observed = Vec::new();
    let copied = session
        .copy_data(&source, &target, data.len() as u64, &mut |chunk| {
            observed.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
    assert_eq!(copied, data.len() as u64);
    assert_eq!(observed, data);
    session.close(source).unwrap();
    session.close(target).unwrap();
    assert_eq!(fs::read(directory.path().join("to")).unwrap(), data);
}

fn small(name: &'static [u8], size: u32) -> SmallFile<'static> {
    SmallFile {
        handle: Handle(name.to_vec()),
        path: name,
        size,
    }
}

/// Every request of a group arrives before the first answer, and each
/// file's CLOSE, which parallel servers finish reads before, precedes the
/// LSTAT that proves it unchanged.
#[test]
fn small_files_are_read_closed_and_stated_in_one_exchange() {
    let mut session = fixture(snappy(), |mut server| {
        server.handshake();
        let mut asked = Vec::new();
        for _ in 0..7 {
            let Some((kind, id, _)) = server.request() else {
                return;
            };
            asked.push((kind, id));
        }
        let kinds: Vec<_> = asked.iter().map(|(kind, _)| *kind).collect();
        let whole = [wire::READ, wire::READ, wire::CLOSE, wire::LSTAT];
        assert_eq!(kinds, [&whole[..], &whole[1..]].concat());
        let ids: Vec<_> = asked.iter().map(|(_, id)| *id).collect();
        server.data(ids[0], b"data");
        server.status(ids[1], wire::STATUS_EOF);
        // A refused CLOSE says nothing about the bytes read.
        server.status(ids[2], wire::STATUS_PERMISSION_DENIED);
        server.attrs(ids[3]);
        server.status(ids[4], wire::STATUS_EOF);
        server.status(ids[5], wire::STATUS_OK);
        server.attrs(ids[6]);
        server.serve(|server, _, id, _| server.attrs(id));
    });
    let read = session
        .read_small_files(vec![small(b"full", 4), small(b"empty", 0)])
        .unwrap();
    let data: Vec<_> = read.into_iter().map(|file| file.unwrap().data).collect();
    assert_eq!(data, [b"data".to_vec(), Vec::new()]);
    session.lstat(b"next").unwrap();
}

/// Anything but the whole file, its end and then its stat proves nothing,
/// and costs neither the other files nor the session.
#[test]
fn a_small_file_is_unproven_unless_every_answer_fits() {
    type Answers = fn(&mut Fake, [u32; 4]);
    let end = |server: &mut Fake, [_, probe, close, stat]: [u32; 4]| {
        server.status(probe, wire::STATUS_EOF);
        server.status(close, wire::STATUS_OK);
        server.attrs(stat);
    };
    let cases: [(&str, Answers); 7] = [
        ("short", |server, ids| {
            server.data(ids[0], b"dat");
            server.status(ids[1], wire::STATUS_EOF);
            server.status(ids[2], wire::STATUS_OK);
            server.attrs(ids[3]);
        }),
        ("ended", |server, ids| {
            server.status(ids[0], wire::STATUS_EOF);
            server.status(ids[1], wire::STATUS_EOF);
            server.status(ids[2], wire::STATUS_OK);
            server.attrs(ids[3]);
        }),
        ("refused", |server, ids| {
            server.status(ids[0], wire::STATUS_PERMISSION_DENIED);
            server.status(ids[1], wire::STATUS_EOF);
            server.status(ids[2], wire::STATUS_OK);
            server.attrs(ids[3]);
        }),
        ("grown", |server, ids| {
            server.data(ids[0], b"data");
            server.data(ids[1], b"+");
            server.status(ids[2], wire::STATUS_OK);
            server.attrs(ids[3]);
        }),
        ("gone", |server, ids| {
            server.data(ids[0], b"data");
            server.status(ids[1], wire::STATUS_EOF);
            server.status(ids[2], wire::STATUS_OK);
            server.status(ids[3], wire::STATUS_NO_SUCH_FILE);
        }),
        ("stated before the read", |server, ids| {
            server.attrs(ids[3]);
            server.data(ids[0], b"data");
            server.status(ids[1], wire::STATUS_EOF);
            server.status(ids[2], wire::STATUS_OK);
        }),
        ("stated before the end", |server, ids| {
            server.data(ids[0], b"data");
            server.attrs(ids[3]);
            server.status(ids[1], wire::STATUS_EOF);
            server.status(ids[2], wire::STATUS_OK);
        }),
    ];
    for (name, answers) in cases {
        let mut session = fixture(quick(), move |mut server| {
            server.handshake();
            let ids: Vec<u32> = (0..8).map(|_| server.request().unwrap().1).collect();
            answers(&mut server, ids[..4].try_into().unwrap());
            server.data(ids[4], b"good");
            end(&mut server, ids[4..].try_into().unwrap());
            server.serve(|server, _, id, _| server.attrs(id));
        });
        let read = session
            .read_small_files(vec![small(b"odd", 4), small(b"fine", 4)])
            .unwrap();
        assert!(read[0].is_none(), "{name}");
        assert_eq!(read[1].as_ref().unwrap().data, b"good", "{name}");
        session.lstat(b"next").unwrap();
    }
}

#[test]
fn opens_in_one_exchange_answer_for_their_own_path() {
    let directory = tempfile::tempdir().unwrap();
    let Some(mut session) = session(directory.path()) else {
        return;
    };
    fs::write(directory.path().join("there"), b"data").unwrap();
    let mut handles = session
        .open_read_each(&[b"missing".to_vec(), b"there".to_vec()])
        .unwrap();
    let there = handles.pop().unwrap().unwrap();
    let missing = handles.pop().unwrap().unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    let file = SmallFile {
        handle: there,
        path: b"there",
        size: 4,
    };
    let read = session.read_small_files(vec![file]).unwrap();
    let whole = read.into_iter().next().unwrap().unwrap();
    assert_eq!(whole.data, b"data");
    assert_eq!(whole.after, session.lstat(b"there").unwrap());
}

/// What a scripted server answers to each request `write_closing` sends.
#[derive(Clone, Copy)]
struct Refusals {
    write: u32,
    close: u32,
    set: u32,
    stat: u32,
}

const ACCEPTED: Refusals = Refusals {
    write: wire::STATUS_OK,
    close: wire::STATUS_OK,
    set: wire::STATUS_OK,
    stat: wire::STATUS_OK,
};

/// Write one small file to a server that answers only once it has all four
/// requests, and check that the session stays usable.
fn write_small(answers: Refusals) -> io::Result<Option<Attributes>> {
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        let asked: Vec<_> = (0..4).map(|_| server.request().unwrap()).collect();
        let kinds: Vec<_> = asked.iter().map(|(kind, ..)| *kind).collect();
        assert_eq!(
            kinds,
            [wire::WRITE, wire::CLOSE, wire::SETSTAT, wire::LSTAT]
        );
        server.status(asked[0].1, answers.write);
        server.status(asked[1].1, answers.close);
        server.status(asked[2].1, answers.set);
        match answers.stat {
            wire::STATUS_OK => server.attrs(asked[3].1),
            refused => server.status(asked[3].1, refused),
        }
        server.serve(|server, kind, id, _| {
            assert_eq!(kind, wire::LSTAT, "the handle was closed already");
            server.attrs(id);
        });
    });
    let closed = session.write_closing(Handle(b"new".to_vec()), b"new", Some((7, 7)), |sink| {
        sink(b"data")
    });
    session.lstat(b"next").unwrap();
    closed
}

#[test]
fn a_small_write_is_closed_timed_and_stated_in_one_exchange() {
    assert!(write_small(ACCEPTED).unwrap().is_some());
}

/// Requests sent behind a write cannot make up for its refusal, nor for
/// that of the close, where servers report a full disk or quota late.
#[test]
fn a_refused_write_or_close_fails_whatever_followed_it() {
    for answers in [
        Refusals {
            write: 4,
            ..ACCEPTED
        },
        Refusals {
            close: 4,
            ..ACCEPTED
        },
    ] {
        assert!(write_small(answers).is_err());
    }
}

#[test]
fn a_refused_time_or_stat_leaves_the_attributes_unknown() {
    for answers in [
        Refusals {
            set: wire::STATUS_OP_UNSUPPORTED,
            ..ACCEPTED
        },
        Refusals {
            stat: wire::STATUS_NO_SUCH_FILE,
            ..ACCEPTED
        },
    ] {
        assert!(write_small(answers).unwrap().is_none());
    }
}

#[test]
fn a_failed_producer_still_closes_the_file() {
    let (closes, closed) = std::sync::mpsc::channel();
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        server.serve(|server, kind, id, _| match kind {
            wire::LSTAT => server.attrs(id),
            kind => {
                closes.send(kind).unwrap();
                server.status(id, wire::STATUS_OK);
            }
        });
    });
    let error = session
        .write_closing(Handle(b"new".to_vec()), b"new", None, |sink| {
            sink(&vec![0; CHUNK + 1])?;
            Err(io::Error::other("the source failed"))
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "the source failed");
    session.lstat(b"next").unwrap();
    drop(session);
    assert_eq!(
        closed.iter().collect::<Vec<_>>(),
        [wire::WRITE, wire::CLOSE]
    );
}

/// A large file's last writes and the requests behind them stay within the
/// window, so a server may answer all of them in reverse.
#[test]
fn closing_a_large_write_keeps_to_the_window() {
    // As many writes as go out before the first wait, and several windows.
    for size in [(WINDOW - 1) * CHUNK + 5, (2 * WINDOW + 3) * CHUNK + 5] {
        write_large(size);
    }
}

fn write_large(size: usize) {
    let (lengths, written) = std::sync::mpsc::channel();
    let mut session = fixture(quick(), move |mut server| {
        server.handshake();
        let stream = server.stream.try_clone().unwrap();
        let pause = Timespec::try_from(Duration::from_millis(100)).unwrap();
        // All that arrives until the client waits for an answer.
        while let Some(first) = server.request() {
            let mut asked = vec![first];
            while poll(&mut [PollFd::new(&stream, PollFlags::IN)], Some(&pause)).unwrap() > 0 {
                let Some(next) = server.request() else {
                    break;
                };
                asked.push(next);
            }
            assert!(asked.len() <= WINDOW, "{} requests", asked.len());
            for (kind, id, fields) in asked.into_iter().rev() {
                if kind == wire::WRITE {
                    let mut fields = Reader::new(&fields);
                    fields.bytes().unwrap();
                    let offset = fields.u64().unwrap() as usize;
                    lengths
                        .send((offset, fields.bytes().unwrap().len()))
                        .unwrap();
                }
                match kind {
                    wire::LSTAT => server.attrs(id),
                    _ => server.status(id, wire::STATUS_OK),
                }
            }
        }
    });
    let found = session
        .write_closing(Handle(b"new".to_vec()), b"new", Some((7, 7)), |sink| {
            sink(&vec![0; size])
        })
        .unwrap();
    assert!(found.is_none(), "the stat arrived before the writes");
    drop(session);
    let mut written: Vec<_> = written.iter().collect();
    written.sort_unstable();
    let end = written.iter().fold(0, |end, (offset, length)| {
        assert_eq!(*offset, end);
        end + length
    });
    assert_eq!(end, size);
}

#[test]
fn paired_requests_report_each_answer() {
    let directory = tempfile::tempdir().unwrap();
    let Some(mut session) = session(directory.path()) else {
        return;
    };
    fs::write(directory.path().join("taken"), b"data").unwrap();

    let (found, created) = session.lstat_and_create(b"free", b"new", 0o600).unwrap();
    assert_eq!(found.unwrap_err().kind(), io::ErrorKind::NotFound);
    session.close(created.unwrap()).unwrap();
    // The stat does not stop the creation.
    let (found, created) = session.lstat_and_create(b"taken", b"other", 0o600).unwrap();
    assert_eq!(found.unwrap().size, Some(4));
    session.close(created.unwrap()).unwrap();
    assert!(directory.path().join("other").exists());

    let (moved, listed) = session.rename_and_lstat(b"new", b"placed").unwrap();
    moved.unwrap();
    assert_eq!(listed.unwrap(), session.lstat(b"placed").unwrap());
    // A rename still never replaces; the stat describes what was there.
    let (moved, listed) = session.rename_and_lstat(b"placed", b"taken").unwrap();
    assert!(moved.is_err());
    assert_eq!(listed.unwrap().size, Some(4));
    assert_eq!(fs::read(directory.path().join("taken")).unwrap(), b"data");
}

#[test]
fn a_stat_that_overtakes_the_rename_cannot_confirm_placement() {
    let mut session = fixture(quick(), |mut server| {
        server.handshake();
        let (_, rename, _) = server.request().unwrap();
        let (_, stat, _) = server.request().unwrap();
        server.attrs(stat);
        server.status(rename, wire::STATUS_OK);
        server.serve(|server, _, id, _| server.attrs(id));
    });
    let (moved, listed) = session.rename_and_lstat(b"new", b"placed").unwrap();
    moved.unwrap();
    assert!(listed.is_err());
    session.lstat(b"next").unwrap();
}
