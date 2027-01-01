//! Copies where at least one side is an SFTP server or another Mac's
//! folder. Data streams through Foldover; the target receives it under a
//! temporary name, the content digest is checked against the plan, and
//! only then is it placed.

use std::cell::{Cell, RefCell};
use std::io;
use std::time::SystemTime;

use foldover_fs::{NativeMetadata, PARTIAL_MIN_BYTES, Resume};
use foldover_net::sftp::{Attributes, FileKind, Session};
use foldover_proto::peer::IncomingKind;
use foldover_types::{Digest, EntryContent, EntryKind, EntryVersion, ScanControl, SyncPath};

use super::{
    DEFAULT_DIRECTORY, DEFAULT_FILE, Listed, PERMISSION_BITS, SftpEndpoint, file_version,
    write_error,
};
use crate::local::{Archiving, Carried};
use crate::{
    ApplyError, Endpoint, Expected, ForeignMetadata, ObservedEntry, RunScope, ScanError, Written,
};

/// What a source provides for one entry.
enum Source<'a> {
    Local(&'a crate::LocalEndpoint, crate::LocalEntry),
    Sftp(&'a SftpEndpoint, Attributes),
    Peer(crate::remote::PeerSource),
}

impl Source<'_> {
    fn metadata(&self) -> ForeignMetadata {
        match self {
            Self::Local(_, entry) => crate::LocalEndpoint::foreign_metadata(entry),
            Self::Sftp(_, attributes) => SftpEndpoint::foreign_metadata(attributes),
            Self::Peer(source) => source.metadata(),
        }
    }

    /// What a copy to or from another Mac carries besides data, mode and
    /// time; None where the source keeps none of it, as on SFTP servers.
    fn native(&self, run: &RunScope) -> Result<Option<NativeMetadata>, ApplyError> {
        match self {
            Self::Local(endpoint, entry) if entry.link_target().is_none() => endpoint
                .native_metadata(entry, run.options().metadata())
                .map(Some),
            Self::Local(..) | Self::Sftp(..) => Ok(None),
            Self::Peer(source) => Ok(source.native().cloned()),
        }
    }

    fn link_target(
        &self,
        path: &SyncPath,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Vec<u8>, ApplyError> {
        match self {
            Self::Local(_, entry) => entry
                .link_target()
                .map(<[u8]>::to_vec)
                .ok_or_else(|| ApplyError::Unsupported(path.clone())),
            Self::Sftp(endpoint, _) => Ok(endpoint.read_link(path, control)?),
            Self::Peer(source) => source
                .link_target()
                .map(<[u8]>::to_vec)
                .ok_or_else(|| ApplyError::Unsupported(path.clone())),
        }
    }

    /// Push the file's data from byte `from`; a failure of the source
    /// carries the endpoint's error out through `error`, since the sink
    /// only speaks `io::Error`. A failure of the sink is the
    /// destination's and comes back as it was, with `error` left empty:
    /// the source's reader would report it as its own. Another Mac was
    /// asked for that offset when the source was opened.
    fn push(
        &self,
        path: &SyncPath,
        from: u64,
        run: &RunScope,
        control: &mut dyn FnMut() -> ScanControl,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
        error: &RefCell<Option<ApplyError>>,
    ) -> io::Result<Option<Digest>> {
        // PLAN.md §4.9: the pair's bandwidth limit paces the data as it
        // goes. The wait asks the control too, so a cancel is not held
        // up; the reader asks it between chunks, never during a wait.
        let control = RefCell::new(control);
        // A cancel during a wait reaches the source as a failed write, so
        // it is noted here to come out as the cancel it is.
        let cancelled = Cell::new(false);
        // What the destination failed a chunk with, kept here while the
        // source's reader unwinds with a stand-in.
        let refused = RefCell::new(None);
        let mut checked = || {
            let state = (*control.borrow_mut())();
            if state == ScanControl::Cancel {
                cancelled.set(true);
            }
            state
        };
        let mut paced = |chunk: &[u8]| {
            if let Some(pace) = run.pace()
                && pace.wait(chunk.len() as u64, &mut || (*control.borrow_mut())())
                    == ScanControl::Cancel
            {
                cancelled.set(true);
                return Err(io::Error::other("cancelled"));
            }
            sink(chunk).map_err(|error| {
                let kind = error.kind();
                *refused.borrow_mut() = Some(error);
                io::Error::from(kind)
            })
        };
        let (control, sink) = (&mut checked, &mut paced);
        let pushed = match self {
            // A local source reads the whole file, the skipped part too.
            Self::Local(endpoint, entry) => endpoint
                .read_entry_from(entry, from, control, &mut |chunk| sink(chunk))
                .map(Some),
            Self::Sftp(endpoint, attributes) => endpoint
                .read_file_from(path, attributes, from, control, sink)
                .map(|()| None)
                .map_err(|source| match source {
                    ScanError::Changed(_) => ApplyError::SourceChanged(path.clone()),
                    source => ApplyError::Scan(source),
                }),
            Self::Peer(source) => source.push(path, control, sink).map(|()| None),
        };
        pushed.map_err(|failure| {
            if !cancelled.get()
                && let Some(destination) = refused.take()
            {
                return destination;
            }
            *error.borrow_mut() = Some(match cancelled.get() {
                true => ApplyError::Scan(ScanError::Cancelled),
                false => failure,
            });
            io::Error::other("source failed")
        })
    }
}

/// Make `to`'s `path` hold `from`'s entry and return the version stored,
/// with the entry as observed after the write on a server.
pub(crate) fn copy(
    to: &Endpoint,
    from: &Endpoint,
    path: &SyncPath,
    planned: &ObservedEntry,
    current: Expected<'_>,
    run: &RunScope,
    control: &mut impl FnMut() -> ScanControl,
) -> Result<Written, ApplyError> {
    copy_at(
        SystemTime::now(),
        to,
        from,
        path,
        planned,
        current,
        run,
        control,
    )
}

/// `copy` begun at `began`, the time its source's timestamps are judged
/// by. A test passes a later one, since nothing it does makes a change
/// time old.
#[allow(clippy::too_many_arguments)]
pub(super) fn copy_at(
    began: SystemTime,
    to: &Endpoint,
    from: &Endpoint,
    path: &SyncPath,
    planned: &ObservedEntry,
    current: Expected<'_>,
    run: &RunScope,
    control: &mut impl FnMut() -> ScanControl,
) -> Result<Written, ApplyError> {
    if let Endpoint::Sftp(_) = to {
        super::check_durability(run.options().durability(), path)?;
    }
    // PLAN.md §4.9: a large file continues after what a broken-off copy
    // kept at the destination, unless the run keeps nothing there.
    let kept = match run.archiving() {
        Archiving::Kept => kept(to, planned, control)?,
        Archiving::Off => 0,
    };
    let source = source(from, path, planned, run, control, kept)?;
    let kind = planned.version().kind();
    let expected = planned.version().content();
    match to {
        #[cfg(feature = "simulation")]
        Endpoint::Memory(_) => Err(ApplyError::Unsupported(path.clone())),
        Endpoint::Local(local) => {
            let destination = local.receiving(path, current, run, control)?;
            let received = match kind {
                EntryKind::Directory => {
                    if destination.is_some() {
                        return Err(ApplyError::Unsupported(path.clone()));
                    }
                    let native = source.native(run)?;
                    let carried = Carried {
                        metadata: source.metadata(),
                        native: native.as_ref(),
                    };
                    local.receive_directory(path, carried, run, control)
                }
                EntryKind::Symlink => {
                    let target = source.link_target(path, control)?;
                    local.receive_link(path, destination.as_ref(), &target, run, control)
                }
                EntryKind::File => {
                    let EntryContent::File(content) = expected else {
                        return Err(ApplyError::Unsupported(path.clone()));
                    };
                    let native = source.native(run)?;
                    let failure = RefCell::new(None);
                    let carried = Carried {
                        metadata: source.metadata(),
                        native: native.as_ref(),
                    };
                    let resume = Resume {
                        content,
                        from: kept,
                    };
                    let control = RefCell::new(control);
                    let mut destination_control = || (*control.borrow_mut())();
                    let received = local.receive_file(
                        path,
                        destination.as_ref(),
                        carried,
                        resume,
                        run,
                        &mut destination_control,
                        |sink| {
                            let mut source_control = || (*control.borrow_mut())();
                            source
                                .push(path, kept, run, &mut source_control, sink, &failure)
                                .map(|_| ())
                        },
                    );
                    received.map_err(|error| failure.into_inner().unwrap_or(error))
                }
            };
            received.map(Written::unobserved)
        }
        Endpoint::Sftp(remote) => {
            // Read an SFTP source link before holding the destination's
            // session. Opposite-direction link copies must not each hold one
            // endpoint while waiting for the other's one-session pool.
            let link_target = match kind {
                EntryKind::Symlink => Some(source.link_target(path, control)?),
                EntryKind::File | EntryKind::Directory => None,
            };
            // ADR 0058: a large file from this Mac to a folder that keeps
            // records is staged where a stopped copy can resume. Only a
            // local source returns the whole file's digest from a
            // resumed read; a server that keeps nothing starts over.
            // Nothing hashes what the server kept, so the staged file
            // belongs to this file in this state alone: one written
            // since, a duplicate, or a file changed too recently to tell
            // starts its own.
            let partial = match (&source, run.archiving(), expected) {
                (Source::Local(_, entry), Archiving::Kept, EntryContent::File(content))
                    if planned.size() >= PARTIAL_MIN_BYTES =>
                {
                    crate::LocalEndpoint::source_state(entry, began)
                        .and_then(|state| remote.claim_partial(content, state, planned.size()))
                }
                _ => None,
            };
            let mut session = remote.session_unless_cancelled(control)?;
            let sent = send_on(
                remote,
                &mut session,
                &source,
                path,
                kind,
                link_target.as_deref(),
                expected,
                current,
                partial.as_ref(),
                run,
                control,
            )?;
            // The server confirmed placement but disconnected before the
            // stat. Journal the copy without waiting for a new connection.
            if !session.alive() {
                return Ok(Written::unobserved(sent.0));
            }
            // `written` borrows a session of its own.
            drop(session);
            let policy = run.options().metadata();
            Ok(match sent {
                (version, Some(listed)) => SftpEndpoint::written_as(version, &listed, policy),
                (version, None) => remote.written(path, version, policy, control),
            })
        }
        Endpoint::Peer(remote) => {
            let kind = match kind {
                EntryKind::File => match expected {
                    EntryContent::File(digest) => IncomingKind::File {
                        content: digest.as_bytes().to_vec(),
                        from: kept,
                    },
                    _ => return Err(ApplyError::Unsupported(path.clone())),
                },
                EntryKind::Directory => IncomingKind::Folder,
                EntryKind::Symlink => IncomingKind::Link {
                    target: source.link_target(path, control)?,
                },
            };
            let native = source.native(run)?;
            let failure = RefCell::new(None);
            let carried = Carried {
                metadata: source.metadata(),
                native: native.as_ref(),
            };
            let received = remote.receive(
                path,
                current,
                kind,
                carried,
                run,
                control,
                |sink, checkpoint| {
                    source
                        .push(path, kept, run, checkpoint, sink, &failure)
                        .map(|_| ())
                },
            );
            received
                .map(Written::unobserved)
                .map_err(|error| match error {
                    error @ ApplyError::Write { .. } => failure.into_inner().unwrap_or(error),
                    error => error,
                })
        }
    }
}

/// Give `to`'s `path` `from`'s synced metadata, leaving content alone.
pub(crate) fn update_metadata(
    to: &Endpoint,
    from: &Endpoint,
    path: &SyncPath,
    planned: &ObservedEntry,
    current: &ObservedEntry,
    run: &RunScope,
    control: &mut impl FnMut() -> ScanControl,
) -> Result<EntryVersion, ApplyError> {
    if let Endpoint::Sftp(_) = to {
        super::check_durability(run.options().durability(), path)?;
    }
    if planned.version().content() != current.version().content() {
        return Err(ApplyError::Unsupported(path.clone()));
    }
    // Another Mac sends only the metadata, not the data with it.
    let (metadata, native) = match from {
        Endpoint::Peer(remote) => remote.source_metadata(path, planned, run, control)?,
        _ => {
            let source = source(from, path, planned, run, control, 0)?;
            let native = match to {
                Endpoint::Sftp(_) => None,
                _ => source.native(run)?,
            };
            (source.metadata(), native)
        }
    };
    match to {
        #[cfg(feature = "simulation")]
        Endpoint::Memory(_) => Err(ApplyError::Unsupported(path.clone())),
        Endpoint::Peer(remote) => {
            let carried = Carried {
                metadata,
                native: native.as_ref(),
            };
            remote.receive_metadata(path, current, carried, run, control)
        }
        Endpoint::Local(local) => {
            let carried = Carried {
                metadata,
                native: native.as_ref(),
            };
            local.receive_metadata(path, current, carried, run, control)
        }
        Endpoint::Sftp(remote) => {
            let mut session = remote.session_unless_cancelled(control)?;
            let attributes = receiving_on(
                remote,
                &mut session,
                path,
                Expected::Present(current),
                run,
                control,
            )?
            .ok_or_else(|| ApplyError::DestinationChanged(path.clone()))?;
            if attributes.kind() != FileKind::Symlink {
                remote.update_metadata_on(
                    &mut session,
                    path,
                    current.version().kind(),
                    metadata,
                    run.options().metadata(),
                )?;
            }
            remote.metadata_version_on(
                &mut session,
                path,
                current.version().content(),
                run.options().metadata(),
            )
        }
    }
}

/// How much of `planned` a broken-off copy kept at `to`. Resuming only
/// saves time, so a failure to find out starts the copy over.
fn kept(
    to: &Endpoint,
    planned: &ObservedEntry,
    control: &mut impl FnMut() -> ScanControl,
) -> Result<u64, ApplyError> {
    let EntryContent::File(content) = planned.version().content() else {
        return Ok(0);
    };
    if planned.size() < PARTIAL_MIN_BYTES {
        return Ok(0);
    }
    let kept = match to {
        #[cfg(feature = "simulation")]
        Endpoint::Memory(_) => Ok(0),
        Endpoint::Local(local) => local.partial_length(&content),
        Endpoint::Peer(remote) => remote.partial_length(&content, control),
        // Pipelined SFTP writes may land out of order, leaving holes no
        // digest there would catch; SFTP copies start over.
        Endpoint::Sftp(_) => Ok(0),
    };
    match kept {
        Err(ApplyError::Scan(ScanError::Cancelled)) => Err(ScanError::Cancelled.into()),
        Ok(kept) => Ok(kept.min(planned.size())),
        Err(_) => Ok(0),
    }
}

/// `from`'s entry, a peer's read starting at byte `kept`.
fn source<'a>(
    from: &'a Endpoint,
    path: &SyncPath,
    planned: &ObservedEntry,
    run: &RunScope,
    control: &mut impl FnMut() -> ScanControl,
    kept: u64,
) -> Result<Source<'a>, ApplyError> {
    Ok(match from {
        #[cfg(feature = "simulation")]
        Endpoint::Memory(_) => return Err(ApplyError::Unsupported(path.clone())),
        Endpoint::Local(local) => {
            Source::Local(local, local.source_entry(path, planned, run, control)?)
        }
        // Every destination checks a file's digest as it lands, so
        // hashing it here first would only download it twice; the read
        // checks its stat stays put.
        Endpoint::Sftp(remote) if planned.version().kind() == EntryKind::File => {
            let mut session = remote.session_unless_cancelled(control)?;
            let attributes = remote
                .attributes_on(&mut session, path)?
                .filter(|attributes| {
                    attributes.kind() == FileKind::File && attributes.size == Some(planned.size())
                })
                .ok_or_else(|| ApplyError::SourceChanged(path.clone()))?;
            Source::Sftp(remote, attributes)
        }
        Endpoint::Sftp(remote) => {
            let mut session = remote.session_unless_cancelled(control)?;
            Source::Sftp(
                remote,
                remote
                    .verified_at_on(
                        &mut session,
                        path,
                        planned,
                        run.options().metadata(),
                        control,
                    )
                    .map(|(_, attributes)| attributes)
                    .map_err(|error| match error {
                        ApplyError::DestinationChanged(_)
                        | ApplyError::Scan(ScanError::Changed(_)) => {
                            ApplyError::SourceChanged(path.clone())
                        }
                        error => error,
                    })?,
            )
        }
        Endpoint::Peer(remote) => Source::Peer(remote.read(path, planned, run, kept, control)?),
    })
}

/// What an SFTP `path` holds before receiving: nothing, or the verified
/// entry the plan expected.
fn receiving_on(
    remote: &SftpEndpoint,
    session: &mut Session,
    path: &SyncPath,
    current: Expected<'_>,
    run: &RunScope,
    control: &mut impl FnMut() -> ScanControl,
) -> Result<Option<Attributes>, ApplyError> {
    match current {
        Expected::Absent => match remote.attributes_on(session, path)? {
            None => Ok(None),
            Some(_) => Err(ApplyError::DestinationChanged(path.clone())),
        },
        Expected::Present(current) => remote
            .verified_at_on(session, path, current, run.options().metadata(), control)
            .map(|(_, attributes)| attributes)
            .map(Some)
            .map_err(|error| match error {
                ApplyError::Scan(ScanError::Changed(_)) => {
                    ApplyError::DestinationChanged(path.clone())
                }
                error => error,
            }),
    }
}

/// Send the entry to `path`, which must still hold `current`. Returns the
/// stored version and, for a file, the stat it was placed with if the
/// server gave one.
#[allow(clippy::too_many_arguments)]
fn send_on(
    remote: &SftpEndpoint,
    session: &mut Session,
    source: &Source<'_>,
    path: &SyncPath,
    kind: EntryKind,
    link_target: Option<&[u8]>,
    expected: EntryContent,
    current: Expected<'_>,
    partial: Option<&super::Partial<'_>>,
    run: &RunScope,
    control: &mut impl FnMut() -> ScanControl,
) -> Result<(EntryVersion, Option<Listed>), ApplyError> {
    let options = run.options();
    let policy = options.metadata();
    let metadata = source.metadata();
    let synced_mode = |default: u32| match policy.permissions() {
        foldover_types::Propagation::Sync => metadata.permissions & PERMISSION_BITS,
        foldover_types::Propagation::Ignore => default,
    };
    // A new file's destination is checked as its temporary opens.
    let mut staging = None;
    let destination = match (kind, current, partial) {
        (EntryKind::File, Expected::Absent, None) => {
            staging = Some(remote.stage_absent_on(session, path, synced_mode(DEFAULT_FILE))?);
            None
        }
        _ => receiving_on(remote, session, path, current, run, control)?,
    };
    let destination = destination.as_ref();
    match kind {
        EntryKind::Directory => {
            if destination.is_some() {
                return Err(ApplyError::Unsupported(path.clone()));
            }
            remote
                .make_directory_on(session, path, synced_mode(DEFAULT_DIRECTORY))
                .map_err(|source| match remote.attributes_on(session, path) {
                    Ok(Some(_)) => ApplyError::DestinationChanged(path.clone()),
                    _ => write_error(path, source),
                })?;
            let version = remote.placed_version_on(session, path, None, policy, control)?;
            Ok((version, None))
        }
        EntryKind::Symlink => {
            let target = link_target.expect("a symlink target is read before its destination");
            let staged = remote
                .stage_link_on(session, path.as_bytes(), target)
                .map_err(|source| write_error(path, source))?;
            remote.place_on(session, &staged, path, destination, run)?;
            let version = remote.placed_version_on(session, path, None, policy, control)?;
            Ok((version, None))
        }
        EntryKind::File => {
            let failure = RefCell::new(None);
            let digest = RefCell::new(blake3::Hasher::new());
            // A resumed copy sends only the rest; the source's digest of
            // the whole file stands for the bytes the server kept.
            let whole = Cell::new(None);
            let (staged, attributes) = match partial {
                Some(partial) => {
                    let staged = remote.upload_partial_on(
                        session,
                        partial,
                        synced_mode(DEFAULT_FILE),
                        policy.permissions(),
                        options.durability(),
                        |start, sink| {
                            whole.set(source.push(path, start, run, control, sink, &failure)?);
                            Ok(())
                        },
                    );
                    // A copy of this file in this state takes up what this
                    // one staged without reading it (ADR 0058), so the
                    // staged file stays when a person or the server
                    // stopped the copy. A source that failed while it was
                    // read, changed for one, may have sent other bytes
                    // and is in another state now: nothing would ever
                    // continue what was staged, so it goes at once rather
                    // than with the archive's retention.
                    let source_failed = matches!(
                        *failure.borrow(),
                        Some(ref failure) if !matches!(failure, ApplyError::Scan(ScanError::Cancelled))
                    );
                    if staged.is_err() && source_failed {
                        remote.discard_on(session, &partial.remote);
                    }
                    staged.map(|staged| (staged, None))
                }
                None => {
                    let staging = match staging.take() {
                        Some(staging) => staging,
                        None => remote
                            .open_staging_on(session, path, synced_mode(DEFAULT_FILE))
                            .map_err(|source| write_error(path, source))?,
                    };
                    remote.fill_staging_on(session, staging, metadata, policy, |sink| {
                        source
                            .push(
                                path,
                                0,
                                run,
                                control,
                                &mut |chunk| {
                                    digest.borrow_mut().update(chunk);
                                    sink(chunk)
                                },
                                &failure,
                            )
                            .map(|_| ())
                    })
                }
            }
            .map_err(|source| failure.take().unwrap_or_else(|| write_error(path, source)))?;
            let digest = match whole.take() {
                Some(digest) if partial.is_some() => digest,
                _ => Digest::from_bytes(*digest.into_inner().finalize().as_bytes()),
            };
            let version = match attributes {
                Some(attributes) => file_version(&attributes, digest, policy),
                None => remote.set_file_metadata_on(session, &staged, digest, metadata, policy),
            };
            let version = match version {
                Ok(version) if version.content() == expected => version,
                Ok(_) => {
                    remote.discard_on(session, &staged);
                    return Err(ApplyError::ContentNotStored(path.clone()));
                }
                Err(source) => {
                    remote.discard_on(session, &staged);
                    return Err(write_error(path, source));
                }
            };
            let listed = remote.place_on(session, &staged, path, destination, run)?;
            Ok((version, listed))
        }
    }
}
