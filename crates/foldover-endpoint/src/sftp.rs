//! A folder on an SFTP server, with the same rules as a local root:
//! writes are staged under a temporary name, nothing is replaced or
//! removed without moving it to `.foldover/archive`, and versions come
//! from the data itself.
//!
//! What differs from local roots:
//! - metadata is the mode and the modification time in whole seconds;
//!   there are no extended attributes, flags or ACLs;
//! - a replacement is two renames (current version to the archive, new
//!   version into place), so the path is briefly empty;
//! - an unchanged stat is size, time, mode and owner, without an inode;
//! - `Durability::Full` is refused, not downgraded: namespace changes
//!   have no protocol flush.

mod catalog;
mod sessions;
mod spelling;
mod transfer;

pub(crate) use transfer::{copy, update_metadata};

use sessions::{Borrowed, Connect, Sessions};

#[cfg(test)]
use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use foldover_net::sftp::{
    Attributes, FileKind, Handle, SMALL_FILE_BYTES, SMALL_FILES, Session, SmallFile, SshTarget,
    WholeFile,
};
use foldover_types::{
    Digest, Durability, Effort, EndpointId, EntryKind, EntryVersion, MetadataPolicy,
    PathPrefixIndex, Propagation, ScanControl, SftpRoot, SyncPath,
};

use crate::lease::{LEASE_LIMIT, LockFile};
use crate::local::archive::{
    ARCHIVE_ROOT, Found, Pruning, archive_time, archived_page, date_name, parse_run, sibling_name,
};
use crate::local::filter::{IGNORE_FILE, IGNORE_FILE_LIMIT, parse_ignore_file};
use crate::local::version::{Observed, Payload, entry_version, metadata_version};
use crate::local::{
    Archiving, Fingerprint, TEMPORARY_PREFIX, child_path, connection_lost, protected, temporary,
};
use crate::observation_cache::Cache;
use crate::observation_reads::Reads;
use crate::{
    ApplyError, ArchivedItem, ArchivedRun, Filter, ListedEntry, ListedKind, NodeKind, Observation,
    ObserveStep, ObservedEntry, RunScope, ScanError, StatTrust,
};

/// A temporary open for a new file's data.
struct Staging {
    handle: Handle,
    temporary: Vec<u8>,
}

/// A placed entry's stat, asked for no earlier than `observed_at`.
struct Listed {
    attributes: Attributes,
    observed_at: SystemTime,
}

/// Why none of several files was read.
enum Unread {
    Cancelled,
    Lost(io::Error),
}

impl Unread {
    /// The failure as reading `path` alone reports it.
    fn on(&self, path: &SyncPath) -> ScanError {
        match self {
            Self::Cancelled => ScanError::Cancelled,
            Self::Lost(error) => at(Some(path), io::Error::new(error.kind(), error.to_string())),
        }
    }
}

/// Foldover's own folders and files.
const PRIVATE_DIRECTORY: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;
/// Folders and files in the synced tree when modes are not synced; the
/// server's umask narrows them.
const DEFAULT_DIRECTORY: u32 = 0o777;
const DEFAULT_FILE: u32 = 0o666;
const PERMISSION_BITS: u32 = 0o777;
const EXECUTE_BITS: u32 = 0o111;
const IDENTITY_FILE: &[u8] = b".foldover/id";
const IDENTITY_FILE_LIMIT: usize = 64;
const INTERNAL_DIRECTORY: &[u8] = b".foldover";
/// Where large copies stage, by content, so a stopped one resumes
/// (ADR 0058); local folders keep theirs at the same place (ADR 0034).
const PARTIAL_DIRECTORY: &[u8] = b".foldover/partial";
/// Names tried when putting an item back beside a newer one.
const PUT_BACK_ATTEMPTS: u32 = 100;
const RESTORED: &str = "restored";
const SSH_PORT: u16 = 22;

/// Copies a server takes at once when Foldover can open more sessions
/// to it (PLAN.md §4.9).
const PARALLEL_COPIES: NonZeroUsize = NonZeroUsize::new(4).expect("four is not zero");
/// Observation reads are independent of the other endpoint's copy limit.
const PARALLEL_READS: NonZeroUsize = NonZeroUsize::new(8).expect("eight is not zero");
/// Data workers plus a reserve for the run's own thread; leases use a
/// separate session. Refusing servers still clamp the existing pool.
const SESSIONS: usize = PARALLEL_READS.get() + 1;

pub struct SftpEndpoint {
    sessions: Sessions,
    /// Leases beat over their own session, opened on first use: a transfer
    /// holds a session while it calls back into the run, and a beat must
    /// neither wait for the transfer nor deadlock with it.
    lease: Mutex<Option<Box<Session>>>,
    /// How to open more sessions; without one, as for a session made
    /// elsewhere, everything shares that one.
    connect: Option<Connect>,
    /// `host:port`, to tell whether two roots can overlap; unknown for
    /// sessions made elsewhere.
    server: Option<String>,
    /// The root's absolute path on the server, without a trailing slash
    /// unless it is `/`.
    root: Vec<u8>,
    /// Folder listings `listed` fetched, kept exact by the run's
    /// mutations: a bulk replace in one folder lists it once, not once
    /// per respellable name. Updating a hit in place is exact because
    /// only the names matter; a mutation that cannot be tracked exactly
    /// marks the folder Dirty instead — a stale hit could write a path
    /// in the wrong spelling, a refetch costs one `read_dir`. Indexed
    /// and bounded, so a wide folder costs one lookup, not one scan.
    listings: Mutex<spelling::Listings>,
    /// The priority the observation's readers take: `Full` until a run
    /// says. Their number stays: they wait on the server, not the
    /// processor (ADR 0054).
    effort: Effort,
    /// Contents being staged in `PARTIAL_DIRECTORY`, so two copies of
    /// one content in a run never write one file. Boxed: every
    /// `Endpoint` is as large as this one.
    partials: Box<Mutex<std::collections::HashSet<[u8; 32]>>>,
}

/// A content claimed for staging at `remote` in `PARTIAL_DIRECTORY`
/// (ADR 0058), released when dropped. The file is named after the
/// content and the state of the file it is read from, so only a copy of
/// that file, not written since, finds and continues it.
pub(crate) struct Partial<'a> {
    endpoint: &'a SftpEndpoint,
    content: [u8; 32],
    /// The whole file's length.
    size: u64,
    remote: Vec<u8>,
}

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        self.endpoint
            .partials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.content);
    }
}

impl SftpEndpoint {
    pub fn open(location: &SftpRoot) -> Result<Self, ScanError> {
        let target = SshTarget {
            host: location.host().to_owned(),
            user: location.user().map(str::to_owned),
            port: location.port(),
        };
        let session = Session::connect(&target)
            .map_err(|source| ScanError::Unreachable(source.to_string()))?;
        let mut endpoint = Self::with_session(session, location.path())?;
        endpoint.connect = Some(std::sync::Arc::new(move || Session::connect(&target)));
        endpoint.server = Some(format!(
            "{}:{}",
            location.host(),
            location.port().unwrap_or(SSH_PORT)
        ));
        Ok(endpoint)
    }

    /// How two roots on servers nest; unknown servers never overlap.
    /// Hostnames fold case like DNS; roots still compare as raw bytes,
    /// since the server's filesystem may be case-sensitive.
    pub fn relation_to(&self, other: &Self) -> crate::RootRelation {
        let same_server = match (&self.server, &other.server) {
            (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
            _ => false,
        };
        if !same_server {
            return crate::RootRelation::Disjoint;
        }
        let below = |root: &[u8], other: &[u8]| {
            root.strip_prefix(other)
                .is_some_and(|rest| rest.starts_with(b"/") || other == b"/")
        };
        if self.root == other.root {
            crate::RootRelation::Same
        } else if below(&other.root, &self.root) {
            crate::RootRelation::Contains
        } else if below(&self.root, &other.root) {
            crate::RootRelation::Within
        } else {
            crate::RootRelation::Disjoint
        }
    }

    /// Talk to an SFTP server program on standard streams instead of over
    /// SSH, e.g. OpenSSH's `sftp-server` in tests.
    pub fn spawn(
        program: &std::path::Path,
        arguments: &[&std::ffi::OsStr],
        path: &[u8],
    ) -> Result<Self, ScanError> {
        let session = Session::spawn(program, arguments).map_err(io_error)?;
        let mut endpoint = Self::with_session(session, path)?;
        let (program, arguments) = (
            program.to_owned(),
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>(),
        );
        endpoint.connect = Some(std::sync::Arc::new(move || {
            let arguments: Vec<&std::ffi::OsStr> = arguments
                .iter()
                .map(std::ffi::OsString::as_os_str)
                .collect();
            Session::spawn(&program, &arguments)
        }));
        Ok(endpoint)
    }

    /// Use an existing session, e.g. to a local `sftp-server` in tests.
    /// `path` is absolute, or `~` and `~/…` below the login's home.
    pub fn with_session(mut session: Session, path: &[u8]) -> Result<Self, ScanError> {
        let mut root = match path.strip_prefix(b"~") {
            Some(below) => [session.real_path(b".").map_err(io_error)?, below.to_vec()].concat(),
            None => path.to_vec(),
        };
        while root.len() > 1 && root.ends_with(b"/") {
            root.pop();
        }
        match session.lstat(&root) {
            Ok(attributes) if attributes.kind() == FileKind::Directory => {}
            Ok(_) => {
                return Err(io_error(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "The SFTP path is not a folder",
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ScanError::RootMissing);
            }
            Err(error) => return Err(io_error(error)),
        }
        Ok(Self {
            sessions: Sessions::new(session, SESSIONS),
            lease: Mutex::new(None),
            connect: None,
            server: None,
            root,
            listings: Mutex::default(),
            effort: Effort::Full,
            partials: Box::default(),
        })
    }

    /// Observe at `effort` from now on.
    pub fn set_effort(&mut self, effort: Effort) {
        self.effort = effort;
    }

    /// A session to use alone until it drops. Hold one at a time: a
    /// handle opened on it is valid only there.
    fn session(&self) -> Borrowed<'_> {
        self.sessions.borrow(self.connect.as_ref())
    }

    /// `session`, unless `control` cancels while none is free: a server
    /// that went away must not hold up cancelling.
    fn session_unless_cancelled(
        &self,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Borrowed<'_>, ScanError> {
        let mut stopped = || control() == ScanControl::Cancel;
        self.sessions
            .borrow_unless(self.connect.as_ref(), &mut stopped)
            .ok_or(ScanError::Cancelled)
    }

    /// How many copies the server takes at once: one without a way to
    /// open more sessions.
    pub fn workers(&self) -> NonZeroUsize {
        match self.connect {
            Some(_) => PARALLEL_COPIES,
            None => NonZeroUsize::MIN,
        }
    }

    /// Run `request` over the lease session, opening it first if needed;
    /// a failed request drops it, so the next one reconnects.
    fn on_lease_session<T>(
        &self,
        request: impl FnOnce(&mut Session) -> io::Result<T>,
    ) -> io::Result<T> {
        let Some(connect) = &self.connect else {
            return request(&mut self.session());
        };
        let mut lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
        if lease.is_none() {
            *lease = Some(Box::new(connect()?));
        }
        let result = request(lease.as_mut().expect("opened above"));
        if result.is_err() {
            *lease = None;
        }
        result
    }

    /// The root's absolute path on the server, `~` resolved.
    pub fn path(&self) -> &[u8] {
        &self.root
    }

    /// The server path of `path` below the root.
    fn remote(&self, path: &[u8]) -> Vec<u8> {
        if self.root == b"/" {
            return [b"/".as_slice(), path].concat();
        }
        [self.root.as_slice(), b"/", path].concat()
    }

    /// Read the root's listing: permissions refuse listings, not opening.
    pub fn probe_access(&self) -> Result<(), ScanError> {
        self.session().probe_directory(&self.root).map_err(io_error)
    }

    /// One directory's entries for a quick change check; `None` once the
    /// directory is gone.
    pub fn list(
        &self,
        directory: Option<&SyncPath>,
        filter: &Filter,
    ) -> Result<Option<Vec<ListedEntry>>, ScanError> {
        let entries = match directory {
            None => self.session().read_dir(&self.root),
            Some(path) => self.on_stored(path.as_bytes(), |remote| self.session().read_dir(remote)),
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(source) => return Err(at(directory, source)),
        };
        let listed = entries
            .into_iter()
            .filter(|(name, _)| !protected(name))
            .filter_map(|(name, attributes)| {
                let kind = match attributes.kind() {
                    FileKind::Directory => ListedKind::Directory,
                    _ => ListedKind::Other,
                };
                ListedEntry::kept(
                    directory,
                    filter,
                    name,
                    kind,
                    attributes.size.unwrap_or(0),
                    attributes
                        .modified()
                        .map(|seconds| UNIX_EPOCH + Duration::from_secs(u64::from(seconds))),
                )
            })
            .collect();
        Ok(Some(listed))
    }

    /// The identity this root carries, or `None` before its first sync.
    pub fn identity(&self) -> Result<Option<EndpointId>, ScanError> {
        let Some(content) = self.read_small(IDENTITY_FILE, IDENTITY_FILE_LIMIT)? else {
            return Ok(None);
        };
        let text = content.strip_suffix(b"\n").unwrap_or(&content);
        EndpointId::from_hex(text)
            .map(Some)
            .ok_or(ScanError::InvalidIdentity)
    }

    /// Whether this folder can hold Foldover's records, as a Backup
    /// target without them need not (PLAN.md §3.6). A folder with an
    /// identity holds them; otherwise a probe file is uploaded to
    /// `.foldover` and removed, with `.foldover` itself if it was new.
    pub fn probe_records(&self) -> Result<(), ApplyError> {
        if self.identity()?.is_some() {
            return Ok(());
        }
        let internal = SyncPath::try_from(INTERNAL_DIRECTORY).expect("the internal path is valid");
        let existed = self.attributes(&internal)?.is_some();
        self.make_directories(INTERNAL_DIRECTORY, PRIVATE_DIRECTORY)
            .map_err(|source| write_error(&internal, source))?;
        let mut probe = INTERNAL_DIRECTORY.to_vec();
        probe.extend_from_slice(format!("/probe-{}", uuid::Uuid::new_v4().simple()).as_bytes());
        let uploaded = self.upload(&probe, PRIVATE_FILE, Durability::Standard, |sink| sink(b""));
        let mut session = self.session();
        if let Ok(temporary) = &uploaded {
            let _ = self.removed_file_on(&mut session, temporary);
        }
        if !existed {
            let internal_remote = self.remote(INTERNAL_DIRECTORY);
            if session.remove_directory(&internal_remote).is_ok() {
                self.note_gone(&internal_remote);
            }
        }
        uploaded
            .map(|_| ())
            .map_err(|source| write_error(&internal, source))
    }

    /// The root's identity, writing a new one if it has none.
    pub fn ensure_identity(&self, durability: Durability) -> Result<EndpointId, ApplyError> {
        let path = SyncPath::try_from(IDENTITY_FILE).expect("the identity path is valid");
        check_durability(durability, &path)?;
        if let Some(identity) = self.identity()? {
            return Ok(identity);
        }
        let identity = EndpointId::from_bytes(*uuid::Uuid::new_v4().as_bytes());
        self.make_directories(INTERNAL_DIRECTORY, PRIVATE_DIRECTORY)
            .map_err(|source| write_error(&path, source))?;
        let content = format!("{identity}\n");
        let temporary = self
            .upload(IDENTITY_FILE, PRIVATE_FILE, durability, |sink| {
                sink(content.as_bytes())
            })
            .map_err(|source| write_error(&path, source))?;
        let placed = self.renamed(&temporary, &self.remote(IDENTITY_FILE));
        if placed.is_err() {
            let _ = self.removed_file(&temporary);
            // Another writer was first; its identity stands.
            return self.identity()?.ok_or(ApplyError::DestinationChanged(path));
        }
        Ok(identity)
    }

    pub(crate) fn read_lock_file(&self, file: LockFile) -> Result<Option<Vec<u8>>, ScanError> {
        let remote = self.remote(file.path());
        self.on_lease_session(|session| read_small_on(session, &remote, LEASE_LIMIT))
            .map_err(io_error)
    }

    /// Write `file` unless it exists; whether it was written. The final path
    /// is opened exclusively, independent of the server's rename semantics.
    pub(crate) fn create_lock_file(
        &self,
        file: LockFile,
        content: &[u8],
    ) -> Result<bool, ApplyError> {
        let remote = self.remote(file.path());
        self.on_lease_session(|session| {
            self.make_directories_on(session, INTERNAL_DIRECTORY, PRIVATE_DIRECTORY)?;
            let handle = match session.create_new(&remote, PRIVATE_FILE) {
                Ok(handle) => handle,
                Err(error) => {
                    if !Self::answered(&error) {
                        self.forget_parent(&remote);
                    }
                    return match read_small_on(session, &remote, LEASE_LIMIT) {
                        Ok(Some(_)) => {
                            self.note_added(&remote);
                            Ok(false)
                        }
                        Ok(None) => Err(error),
                        Err(read_error) => Err(read_error),
                    };
                }
            };
            self.note_added(&remote);
            let written = session.write_chunks(&handle, |sink| sink(content));
            let closed = session.close(handle);
            match written.and(closed) {
                Ok(()) => match read_small_on(session, &remote, LEASE_LIMIT) {
                    Ok(Some(written)) if written == content => Ok(true),
                    // A reclaimer may have replaced an incomplete file while
                    // this write was delayed. Never claim its record as ours.
                    Ok(_) => Ok(false),
                    Err(error) => Err(error),
                },
                // A conditional remove is unavailable. Leave a partial or
                // uncertain record for TTL recovery: deleting by name could
                // remove a successor that reclaimed it while this call hung.
                Err(error) => Err(error),
            }
        })
        .map_err(|source| write_error(&lock_path(file), source))
    }

    pub(crate) fn remove_lock_file(&self, file: LockFile) -> Result<(), ApplyError> {
        let remote = self.remote(file.path());
        self.on_lease_session(|session| match self.removed_file_on(session, &remote) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        })
        .map_err(|source| write_error(&lock_path(file), source))
    }

    /// Move the claim over the lock.
    pub(crate) fn promote_claim(&self) -> Result<(), ApplyError> {
        let (claim, lock) = (
            self.remote(LockFile::Claim.path()),
            self.remote(LockFile::Lock.path()),
        );
        self.on_lease_session(|session| self.rename_replacing_on(session, &claim, &lock))
            .map_err(|source| write_error(&lock_path(LockFile::Lock), source))
    }

    pub fn ignore_rules(&self) -> Result<Vec<String>, ScanError> {
        match self.read_small(IGNORE_FILE, IGNORE_FILE_LIMIT as usize)? {
            Some(content) => parse_ignore_file(content),
            None => Ok(Vec::new()),
        }
    }

    /// Bytes an unprivileged writer can still use; unknown when the server
    /// cannot tell, which skips the free-space gate.
    pub fn available_space(&self) -> Result<u64, ScanError> {
        match self.session().available_space(&self.root) {
            Ok(available) => Ok(available),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => Ok(u64::MAX),
            Err(error) => Err(io_error(error)),
        }
    }

    /// Reobserve contents and link targets. SFTP stat holds no file
    /// identity or change time, so it proves a file unchanged only where
    /// `trust` allows (ADR 0057); link targets are always read again.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_owned(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: foldover_types::PathMap<ObservedEntry>,
        base: std::sync::Arc<foldover_types::PathMap<foldover_types::BaselineEntry>>,
        side: foldover_types::Side,
        hints: crate::ObservationHints,
        trust: StatTrust,
        control: &mut impl FnMut() -> ScanControl,
        progress: &mut impl FnMut(ObserveStep),
    ) -> Result<Observation, ScanError> {
        let (observation, previous) =
            Observation::recycling_with_hints(previous, base, side, hints);
        self.observe_cached(
            policy,
            filter,
            &previous,
            trust,
            observation,
            control,
            progress,
        )
    }

    pub fn observe_from(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: &impl crate::PreviousObservation,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Observation, ScanError> {
        self.observe_reporting(policy, filter, previous, control, &mut |_| {})
    }

    /// `observe_from`, reporting each entry as it is found and again once
    /// its version is known. The walk lists one directory at a time and
    /// streams its file jobs to one bounded reader pool. Each folder's
    /// listing is released before the walk reaches the next. A single wide
    /// flat folder is still materialized by `Session::read_dir`, which
    /// returns the whole folder as one `Vec`; only the walk's own inventory
    /// is bounded, not the server's per-folder reply.
    pub fn observe_reporting(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: &impl crate::PreviousObservation,
        control: &mut impl FnMut() -> ScanControl,
        progress: &mut impl FnMut(ObserveStep),
    ) -> Result<Observation, ScanError> {
        self.observe_cached(
            policy,
            filter,
            &Cache::Borrowed(previous),
            StatTrust::Read,
            Observation::default(),
            control,
            progress,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_cached(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: &Cache<'_>,
        trust: StatTrust,
        observation: Observation,
        control: &mut impl FnMut() -> ScanControl,
        progress: &mut impl FnMut(ObserveStep),
    ) -> Result<Observation, ScanError> {
        let workers = match self.connect {
            Some(_) => PARALLEL_READS,
            None => NonZeroUsize::MIN,
        };
        if workers == NonZeroUsize::MIN {
            self.observe_reporting_serial(
                policy,
                filter,
                previous,
                trust,
                observation,
                control,
                progress,
            )
        } else {
            self.observe_reporting_overlapped(
                policy,
                filter,
                previous,
                trust,
                observation,
                control,
                progress,
                workers,
            )
        }
    }

    /// The walk and its reads on this thread, one entry at a time.
    #[allow(clippy::too_many_arguments)]
    fn observe_reporting_serial(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: &Cache<'_>,
        trust: StatTrust,
        mut observation: Observation,
        control: &mut impl FnMut() -> ScanControl,
        progress: &mut impl FnMut(ObserveStep),
    ) -> Result<Observation, ScanError> {
        let mut unavailable = PathPrefixIndex::default();
        self.walk_observation(
            policy,
            filter,
            previous,
            trust,
            &mut observation,
            &mut unavailable,
            control,
            progress,
            |files, observation, unavailable, progress, mut control| {
                let entries = self.observe_files(&files, previous, policy, trust, &mut control);
                for ((path, _), entry) in files.iter().zip(entries) {
                    record(observation, unavailable, path, entry)?;
                    progress(ObserveStep::Checked);
                }
                Ok(())
            },
        )?;
        if control() == ScanControl::Cancel {
            return Err(ScanError::Cancelled);
        }
        Self::finish_observation(observation, unavailable)
    }

    /// The walk on this thread, the reads on one bounded pool scoped to the
    /// whole walk. This thread alone asks `control`, reports `progress`, and
    /// mutates the observation and the unavailable index; a worker only
    /// captures the verified versions of one job's files and checks the
    /// shared stop.
    #[allow(clippy::too_many_arguments)] // Mirrors the serial walk plus the pool its jobs use.
    fn observe_reporting_overlapped(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: &Cache<'_>,
        trust: StatTrust,
        mut observation: Observation,
        control: &mut impl FnMut() -> ScanControl,
        progress: &mut impl FnMut(ObserveStep),
        workers: NonZeroUsize,
    ) -> Result<Observation, ScanError> {
        let mut unavailable = PathPrefixIndex::default();
        let stop = AtomicBool::new(false);
        let read = |files: &Vec<(SyncPath, Attributes)>, asked: &dyn Fn() -> ScanControl| {
            self.observe_files(files, previous, policy, trust, &mut || asked())
        };
        let (walked, finish_reads) = thread::scope(|threads| {
            let mut pending = Reads::start(threads, workers, self.effort, &stop, &read);
            let walked = self.walk_observation(
                policy,
                filter,
                previous,
                trust,
                &mut observation,
                &mut unavailable,
                control,
                progress,
                |files, observation, unavailable, progress, mut control| {
                    pending.submit(
                        files,
                        &mut |files, entries| {
                            for ((path, _), entry) in files.iter().zip(entries) {
                                record(observation, unavailable, path, entry)?;
                                progress(ObserveStep::Checked);
                            }
                            Ok(())
                        },
                        &mut control,
                    )
                },
            );
            if walked.is_err() {
                // A producer failure is terminal even when a caller's
                // cancellation callback returns Continue on its next call.
                stop.store(true, Ordering::Relaxed);
            }
            let finish_reads = pending.finish(
                &mut |files, entries| {
                    for ((path, _), entry) in files.iter().zip(entries) {
                        record(&mut observation, &mut unavailable, path, entry)?;
                        progress(ObserveStep::Checked);
                    }
                    Ok(())
                },
                control,
            );
            (walked, finish_reads)
        });
        walked?;
        finish_reads?;
        Self::finish_observation(observation, unavailable)
    }

    /// Walk the tree, streaming one listing batch at a time. `submit`
    /// verifies listed files on this thread or on the reader pool: up to
    /// `SMALL_FILES` small ones of a folder together, which are read in
    /// the same round trips, and any other entry alone. A
    /// directory settles here, needing no server request, and so does a
    /// file whose stat `trust` lets prove its stored version.
    #[allow(clippy::too_many_arguments)] // One walk, one handoff, one settle.
    fn walk_observation(
        &self,
        policy: MetadataPolicy,
        filter: &Filter,
        previous: &Cache<'_>,
        trust: StatTrust,
        observation: &mut Observation,
        unavailable: &mut PathPrefixIndex,
        control: &mut impl FnMut() -> ScanControl,
        progress: &mut impl FnMut(ObserveStep),
        mut submit: impl FnMut(
            Vec<(SyncPath, Attributes)>,
            &mut Observation,
            &mut PathPrefixIndex,
            &mut dyn FnMut(ObserveStep),
            &mut dyn FnMut() -> ScanControl,
        ) -> Result<(), ScanError>,
    ) -> Result<(), ScanError> {
        let mut directories: Vec<Option<SyncPath>> = vec![None];
        while let Some(directory) = directories.pop() {
            if control() == ScanControl::Cancel {
                return Err(ScanError::Cancelled);
            }
            let remote = match &directory {
                None => self.root.clone(),
                Some(path) => self.remote(path.as_bytes()),
            };
            // A directory's whole listing is one batch. The session is
            // released before any queue handoff, so a full queue never
            // waits on a held session. A wide flat folder is still
            // materialized here by `Session::read_dir`, which returns its
            // entries as one `Vec`; only the walk's own inventory is
            // bounded, not the server's per-folder reply.
            let entries = {
                let mut session = self.session_unless_cancelled(control)?;
                match session.read_dir(&remote) {
                    Ok(entries) => entries,
                    Err(source) => {
                        let issue = at(directory.as_ref(), source).into_issue()?;
                        unavailable.insert(&issue.path);
                        observation.skip_issue(issue);
                        continue;
                    }
                }
            };
            let mut small = Vec::new();
            for (name, attributes) in entries {
                if control() == ScanControl::Cancel {
                    return Err(ScanError::Cancelled);
                }
                let Some((path, attributes)) = classify_listing_entry(
                    directory.as_ref(),
                    &name,
                    attributes,
                    filter,
                    previous,
                    observation,
                )?
                else {
                    continue;
                };
                progress(ObserveStep::Listed);
                // A folder that failed after its children were listed
                // covers them too; skip their reads but keep the count.
                if unavailable.contains(&path) {
                    progress(ObserveStep::Checked);
                    continue;
                }
                if attributes.kind() == FileKind::Directory {
                    if control() == ScanControl::Cancel {
                        return Err(ScanError::Cancelled);
                    }
                    let entry =
                        self.observe_entry(&path, &attributes, previous, policy, trust, control);
                    record(observation, unavailable, &path, entry)?;
                    progress(ObserveStep::Checked);
                    directories.push(Some(path));
                } else if let Some(known) = reusable(&path, &attributes, previous, trust) {
                    observation.reuse(path, known);
                    progress(ObserveStep::Checked);
                } else {
                    let files = if small_size(&attributes).is_none() {
                        vec![(path, attributes)]
                    } else {
                        small.push((path, attributes));
                        if small.len() < SMALL_FILES {
                            continue;
                        }
                        std::mem::take(&mut small)
                    };
                    submit(
                        files,
                        &mut *observation,
                        &mut *unavailable,
                        &mut *progress,
                        &mut *control,
                    )?;
                }
            }
            if !small.is_empty() {
                submit(
                    small,
                    &mut *observation,
                    &mut *unavailable,
                    &mut *progress,
                    &mut *control,
                )?;
            }
        }
        Ok(())
    }

    /// Freeze the recorded rows, drop what a late failure covers, and sort
    /// the issues once: reads land in any order and folders settle among
    /// them, so what a run reports depends on neither.
    fn finish_observation(
        mut observation: Observation,
        unavailable: PathPrefixIndex,
    ) -> Result<Observation, ScanError> {
        observation.finish_entries();
        observation.retain_available_paths(|path| !unavailable.contains(path));
        observation
            .issues
            .sort_by(|left, right| left.path.cmp(&right.path));
        Ok(observation)
    }

    /// `observe_entry` for each of `files`, in their order. Several small
    /// ones are read together; one of them that this does not prove, for
    /// whatever reason, is read again alone.
    fn observe_files(
        &self,
        files: &[(SyncPath, Attributes)],
        previous: &Cache<'_>,
        policy: MetadataPolicy,
        trust: StatTrust,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Vec<Result<ObservedEntry, ScanError>> {
        let observed_at = SystemTime::now();
        let read = match files {
            [_] => vec![None],
            _ => match self.read_together(files, control) {
                Ok(read) => read,
                Err(error) => return files.iter().map(|(path, _)| Err(error.on(path))).collect(),
            },
        };
        files
            .iter()
            .zip(read)
            .map(|((path, attributes), read)| match read {
                Some(file) if stat_key(&file.after) != stat_key(attributes) => {
                    Err(ScanError::Changed(Some(path.clone())))
                }
                Some(file) => {
                    let digest = Digest::from_bytes(*blake3::hash(&file.data).as_bytes());
                    let version =
                        entry_version(Payload::File(digest), &observed(attributes)?, policy);
                    Ok(settled(
                        path,
                        attributes,
                        version,
                        observed_at,
                        previous,
                        trust,
                    ))
                }
                None => self.observe_entry(path, attributes, previous, policy, trust, control),
            })
            .collect()
    }

    /// Read several small files on one session in two round trips: one
    /// opens them, the other reads, closes and stats them. `None` for a
    /// file that could not be proven this way. A lost connection fails all
    /// of them: reading one alone would wait for another connection, for
    /// as long as the server is away, before the scan learns of it.
    fn read_together(
        &self,
        files: &[(SyncPath, Attributes)],
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Vec<Option<WholeFile>>, Unread> {
        let paths: Vec<Vec<u8>> = files
            .iter()
            .map(|(path, _)| self.remote(path.as_bytes()))
            .collect();
        let mut session = self
            .session_unless_cancelled(control)
            .map_err(|_| Unread::Cancelled)?;
        let read = session.open_read_each(&paths).and_then(|handles| {
            // A refused open is retried alone: the name may be stored in
            // another spelling.
            let (places, opened): (Vec<usize>, Vec<SmallFile<'_>>) = files
                .iter()
                .zip(&paths)
                .zip(handles)
                .enumerate()
                .filter_map(|(place, (((_, attributes), path), handle))| {
                    let (handle, size) = handle.ok().zip(small_size(attributes))?;
                    Some((place, SmallFile { handle, path, size }))
                })
                .unzip();
            let mut read: Vec<Option<WholeFile>> = files.iter().map(|_| None).collect();
            for (place, file) in places.into_iter().zip(session.read_small_files(opened)?) {
                read[place] = file;
            }
            Ok(read)
        });
        match read {
            Ok(read) => Ok(read),
            Err(error) if connection_lost(error.kind()) => Err(Unread::Lost(error)),
            // The session is unusable, e.g. after a malformed answer, but
            // the files may still be read alone on another.
            Err(_) => Ok(files.iter().map(|_| None).collect()),
        }
    }

    fn observe_entry(
        &self,
        path: &SyncPath,
        attributes: &Attributes,
        previous: &Cache<'_>,
        policy: MetadataPolicy,
        trust: StatTrust,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<ObservedEntry, ScanError> {
        let observed_at = SystemTime::now();
        let version = self.version(path, attributes, policy, control)?;
        Ok(settled(
            path,
            attributes,
            version,
            observed_at,
            previous,
            trust,
        ))
    }

    /// An entry's version from its attributes, reading its data or link.
    fn version(
        &self,
        path: &SyncPath,
        attributes: &Attributes,
        policy: MetadataPolicy,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ScanError> {
        let observed = observed(attributes)?;
        match attributes.kind() {
            // These versions need no server request, so directory-heavy
            // scans should not spend a pooled session on them.
            FileKind::Directory => Ok(entry_version(Payload::Directory, &observed, policy)),
            FileKind::Other => Err(ScanError::UnsupportedEntry(path.clone())),
            FileKind::File | FileKind::Symlink => {
                let mut session = self.session_unless_cancelled(control)?;
                self.version_on(&mut session, path, attributes, policy, control)
            }
        }
    }

    fn version_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        attributes: &Attributes,
        policy: MetadataPolicy,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ScanError> {
        let observed = observed(attributes)?;
        match attributes.kind() {
            FileKind::File => {
                let digest =
                    self.read_range_on(session, path, attributes, 0, control, &mut |_| Ok(()))?;
                Ok(entry_version(Payload::File(digest), &observed, policy))
            }
            FileKind::Directory => Ok(entry_version(Payload::Directory, &observed, policy)),
            FileKind::Symlink => {
                let target = self
                    .on_stored_with(session, path.as_bytes(), |session, remote| {
                        session.read_link(remote)
                    })
                    .map_err(|source| at(Some(path), source))?;
                Ok(entry_version(Payload::Symlink(&target), &observed, policy))
            }
            FileKind::Other => Err(ScanError::UnsupportedEntry(path.clone())),
        }
    }

    /// Push a file's data to `sink` and return its digest. The file must
    /// keep `expected`'s stat throughout.
    #[cfg(test)]
    pub(crate) fn read_file(
        &self,
        path: &SyncPath,
        expected: &Attributes,
        control: &mut impl FnMut() -> ScanControl,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<Digest, ScanError> {
        self.read_range(path, expected, 0, control, sink)
    }

    /// Push a file's data from byte `from` on, for a copy that resumes;
    /// the receiver checks the whole file's digest.
    pub(crate) fn read_file_from(
        &self,
        path: &SyncPath,
        expected: &Attributes,
        from: u64,
        control: &mut impl FnMut() -> ScanControl,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<(), ScanError> {
        self.read_range(path, expected, from, control, sink)
            .map(|_| ())
    }

    /// The digest covers the bytes read, from `from` to the end.
    fn read_range(
        &self,
        path: &SyncPath,
        expected: &Attributes,
        from: u64,
        control: &mut impl FnMut() -> ScanControl,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<Digest, ScanError> {
        // The handle is valid only on the session that opened it.
        let mut session = self.session_unless_cancelled(control)?;
        self.read_range_on(&mut session, path, expected, from, control, sink)
    }

    fn read_range_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        expected: &Attributes,
        from: u64,
        control: &mut impl FnMut() -> ScanControl,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<Digest, ScanError> {
        if expected.size.is_some_and(|size| from > size) {
            return Err(ScanError::Changed(Some(path.clone())));
        }
        let (mut handle, remote) = self
            .on_stored_with(session, path.as_bytes(), |session, remote| {
                session
                    .open_read(remote)
                    .map(|handle| (handle, remote.to_vec()))
            })
            .map_err(|source| at(Some(path), source))?;
        if from == 0
            && let Some(size) = small_size(expected)
        {
            let file = SmallFile {
                handle,
                path: &remote,
                size,
            };
            let read = session
                .read_small_files(vec![file])
                .map_err(|source| at(Some(path), source))?;
            if let Some(whole) = read.into_iter().flatten().next() {
                return deliver(path, expected, &whole, control, sink);
            }
            // Nothing was proven and the handle is closed. Reading step by
            // step from a new one also finds out why.
            handle = session
                .open_read(&remote)
                .map_err(|source| at(Some(path), source))?;
        }
        let mut hasher = blake3::Hasher::new();
        let mut taken = from;
        let mut cancelled = false;
        let mut overrun = false;
        let mut consume = |chunk: &[u8]| {
            if control() == ScanControl::Cancel {
                cancelled = true;
                return Err(io::Error::other("cancelled"));
            }
            taken += chunk.len() as u64;
            // The stat's size is the read's contract: bytes beyond it
            // are a concurrent edit, not this file's content.
            if expected.size.is_some_and(|size| taken > size) {
                overrun = true;
                return Err(io::Error::other("the file grew while reading"));
            }
            hasher.update(chunk);
            sink(chunk)
        };
        let read = match expected.size {
            Some(size) => session.read_from_bounded(&handle, from, size - from, &mut consume),
            None => session.read_from(&handle, from, &mut consume),
        };
        let complete = read.is_ok()
            && !cancelled
            && !overrun
            && expected.size.is_none_or(|size| taken == size);
        let after = if complete {
            Some(session.close_read_and_lstat(handle, &remote))
        } else {
            let _ = session.close(handle);
            None
        };
        if cancelled {
            return Err(ScanError::Cancelled);
        }
        if overrun {
            return Err(ScanError::Changed(Some(path.clone())));
        }
        read.map_err(|source| at(Some(path), source))?;
        // An early end is a change too: fewer bytes than the stat said.
        if expected.size.is_some_and(|size| taken != size) {
            return Err(ScanError::Changed(Some(path.clone())));
        }
        let after = after
            .expect("a complete read closes and re-stats its source")
            .map_err(|source| at(Some(path), source))?;
        if stat_key(&after) != stat_key(expected) {
            return Err(ScanError::Changed(Some(path.clone())));
        }
        Ok(Digest::from_bytes(*hasher.finalize().as_bytes()))
    }

    /// The current attributes at `path`, or `None` when nothing is there.
    pub(crate) fn attributes(&self, path: &SyncPath) -> Result<Option<Attributes>, ScanError> {
        Ok(self.lookup(path)?.map(|(_, attributes)| attributes))
    }

    fn attributes_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
    ) -> Result<Option<Attributes>, ScanError> {
        Ok(self
            .lookup_on(session, path)?
            .map(|(_, attributes)| attributes))
    }

    pub(crate) fn confirm_journal_version(
        &self,
        path: &SyncPath,
        expected: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ApplyError> {
        let mut session = self.session_unless_cancelled(control)?;
        self.verified_at_on(
            &mut session,
            path,
            expected,
            run.options().metadata(),
            control,
        )?;
        Ok(())
    }

    /// Prove `path` still holds `expected`, returning where it is stored
    /// and its attributes without borrowing another session.
    fn verified_at_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        expected: &ObservedEntry,
        policy: MetadataPolicy,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(Vec<u8>, Attributes), ApplyError> {
        let changed = || ApplyError::DestinationChanged(path.clone());
        let (stored, attributes) = self.lookup_on(session, path)?.ok_or_else(changed)?;
        if self.version_on(session, path, &attributes, policy, control)? != expected.version() {
            return Err(changed());
        }
        Ok((stored, attributes))
    }

    pub(crate) fn read_link(
        &self,
        path: &SyncPath,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Vec<u8>, ScanError> {
        let mut session = self.session_unless_cancelled(control)?;
        self.read_link_on(&mut session, path)
    }

    fn read_link_on(&self, session: &mut Session, path: &SyncPath) -> Result<Vec<u8>, ScanError> {
        self.on_stored_with(session, path.as_bytes(), |session, remote| {
            session.read_link(remote)
        })
        .map_err(|source| at(Some(path), source))
    }

    /// The version stored at `path` now, reading data only for links and
    /// directories; files take `content` from the copy just made.
    fn placed_version_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        content: Option<Digest>,
        policy: MetadataPolicy,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ApplyError> {
        let attributes = self
            .attributes_on(session, path)?
            .ok_or_else(|| ApplyError::DestinationChanged(path.clone()))?;
        Ok(match (attributes.kind(), content) {
            (FileKind::File, Some(digest)) => {
                entry_version(Payload::File(digest), &observed(&attributes)?, policy)
            }
            _ => self.version_on(session, path, &attributes, policy, control)?,
        })
    }

    /// Upload into a new temporary beside `path` (a raw path below the
    /// root) and return the temporary's server path.
    pub(crate) fn upload(
        &self,
        path: &[u8],
        permissions: u32,
        durability: Durability,
        produce: impl FnOnce(foldover_net::sftp::Chunks<'_>) -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        self.upload_on(&mut self.session(), path, permissions, durability, produce)
    }

    fn upload_on(
        &self,
        session: &mut Session,
        path: &[u8],
        permissions: u32,
        durability: Durability,
        produce: impl FnOnce(foldover_net::sftp::Chunks<'_>) -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        // Callers refuse Full before staging; stay honest if one does
        // not, before any remote mutation.
        if durability == Durability::Full {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "SFTP cannot guarantee full durability",
            ));
        }
        let temporary = self.beside_on(session, path);
        match write_new(session, temporary.clone(), permissions, produce) {
            // A written temporary joined its parent's listing.
            Ok(written) => {
                self.note_added(&written);
                Ok(written)
            }
            // A failed write may have left a partial file behind.
            Err(error) => {
                self.forget_parent(&temporary);
                Err(error)
            }
        }
    }

    /// Claim staging the `size`-byte file with `content`, read from a
    /// file in state `source`, in the partial folder; `None` while
    /// another copy of the content stages there.
    pub(crate) fn claim_partial(
        &self,
        content: Digest,
        source: crate::local::SourceState,
        size: u64,
    ) -> Option<Partial<'_>> {
        let content = *content.as_bytes();
        let claimed = self
            .partials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(content);
        let hex =
            |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() };
        let name = format!("{}-{}", hex(&content), hex(source.as_bytes()));
        claimed.then(|| Partial {
            endpoint: self,
            content,
            size,
            remote: self.remote(&[PARTIAL_DIRECTORY, b"/", name.as_bytes()].concat()),
        })
    }

    /// Stage `partial`'s file, continuing what a stopped copy of the
    /// same file in the same state left there (ADR 0058). `produce` gets
    /// the byte it starts from and the sink.
    /// Writes are trusted once acknowledged, and only an interrupted
    /// write window past them is sent again: every byte more than
    /// `WRITE_WINDOW_BYTES` before the kept file's end was acknowledged.
    /// A failed write keeps the file for the next copy of this file,
    /// not written since.
    fn upload_partial_on(
        &self,
        session: &mut Session,
        partial: &Partial<'_>,
        permissions: u32,
        propagation: Propagation,
        durability: Durability,
        produce: impl FnOnce(u64, foldover_net::sftp::Chunks<'_>) -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        if durability == Durability::Full {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "SFTP cannot guarantee full durability",
            ));
        }
        let directory = self.remote(PARTIAL_DIRECTORY);
        if let Err(error) = session.lstat(&directory) {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
            // Another copy may have made it meanwhile.
            if let Err(error) = session.make_directory(&directory, DEFAULT_DIRECTORY) {
                session.lstat(&directory).map_err(|_| error)?;
            }
        }
        let kept = match session.lstat(&partial.remote) {
            Ok(kept)
                if kept.kind() == FileKind::File
                    && kept.size.is_some_and(|size| size <= partial.size) =>
            {
                Some(kept)
            }
            // Longer than the file it would be, or not a file: not ours.
            Ok(_) => {
                session.remove_file(&partial.remote)?;
                None
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let (handle, start, final_mode) = if let Some(kept) = kept {
            // An older agent could leave a read-only partial. Only the owning
            // account's write bit is needed to reopen it. Synced permissions
            // are applied before placement, as on a fresh copy.
            let kept_mode = kept.permissions.unwrap_or(0) & PERMISSION_BITS;
            let desired = match propagation {
                Propagation::Sync => None,
                Propagation::Ignore => Some(Self::default_partial_mode(session, &directory)?),
            };
            let (handle, writable_mode) = match session.open_write(&partial.remote) {
                Ok(handle) => (handle, kept_mode),
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied
                        && kept_mode & 0o200 == 0 =>
                {
                    let writable = kept_mode | 0o200;
                    session.set_attributes(
                        &partial.remote,
                        &Attributes {
                            permissions: Some(writable),
                            ..Attributes::default()
                        },
                    )?;
                    (session.open_write(&partial.remote)?, writable)
                }
                Err(error) => return Err(error),
            };
            let start = kept
                .size
                .unwrap_or(0)
                .saturating_sub(foldover_net::sftp::WRITE_WINDOW_BYTES);
            (handle, start, desired.filter(|mode| *mode != writable_mode))
        } else {
            (
                session.create_new(&partial.remote, permissions | 0o200)?,
                0,
                None,
            )
        };
        let end = session
            .write_chunks_from(&handle, start, |sink| produce(start, sink))
            .and_then(|end| {
                // A partial may outlive a settings change. Under Ignore, restore
                // the mode a new file gets under the current server umask.
                if let Some(mode) = final_mode {
                    session.set_handle_attributes(
                        &handle,
                        &Attributes {
                            permissions: Some(mode),
                            ..Attributes::default()
                        },
                    )?;
                }
                Ok(end)
            });
        let closed = session.close(handle);
        let end = end?;
        closed?;
        if end != partial.size
            || session
                .lstat(&partial.remote)?
                .size
                .is_some_and(|size| size != partial.size)
        {
            session.remove_file(&partial.remote)?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SFTP partial has an unexpected length",
            ));
        }
        Ok(partial.remote.clone())
    }

    /// Measure the server's default mode in the directory where a fresh
    /// partial would be created. SFTP v3 does not expose the server's umask.
    fn default_partial_mode(session: &mut Session, directory: &[u8]) -> io::Result<u32> {
        let temporary = [directory, b"/", &temporary_name()].concat();
        let handle = session.create_new(&temporary, DEFAULT_FILE)?;
        let attributes = session
            .close(handle)
            .and_then(|()| session.lstat(&temporary));
        let removed = session.remove_file(&temporary);
        let mode = attributes?.permissions.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "SFTP server omitted the new file's permissions",
            )
        })?;
        removed?;
        Ok(mode & PERMISSION_BITS)
    }

    /// Check that nothing is at `path` and open a temporary beside it for
    /// its new file, in one round trip. The temporary goes again when the
    /// path turns out to be taken; nothing was written to it then.
    fn stage_absent_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        permissions: u32,
    ) -> Result<Staging, ApplyError> {
        // Finding a name stored in another spelling takes several steps.
        if spelling::respellable(path.as_bytes()) {
            return match self.attributes_on(session, path)? {
                None => self
                    .open_staging_on(session, path, permissions)
                    .map_err(|source| write_error(path, source)),
                Some(_) => Err(ApplyError::DestinationChanged(path.clone())),
            };
        }
        let temporary = self.beside_on(session, path.as_bytes());
        let (found, created) = session
            .lstat_and_create(&self.remote(path.as_bytes()), &temporary, permissions)
            .map_err(|source| {
                // The temporary may exist all the same.
                self.forget_parent(&temporary);
                at(Some(path), source)
            })?;
        let taken = match found {
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(source) => Some(at(Some(path), source).into()),
            Ok(_) => Some(ApplyError::DestinationChanged(path.clone())),
        };
        match (taken, created) {
            (None, Ok(handle)) => Ok(Staging { handle, temporary }),
            (None, Err(source)) => {
                self.forget_parent(&temporary);
                Err(write_error(path, source))
            }
            (Some(error), created) => {
                if let Ok(handle) = created {
                    let _ = session.close(handle);
                    self.discard_on(session, &temporary);
                }
                Err(error)
            }
        }
    }

    /// Open a temporary beside `path` for a file that will take its place.
    fn open_staging_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        permissions: u32,
    ) -> io::Result<Staging> {
        let temporary = self.beside_on(session, path.as_bytes());
        match session.create_new(&temporary, permissions) {
            Ok(handle) => Ok(Staging { handle, temporary }),
            Err(error) => {
                self.forget_parent(&temporary);
                Err(error)
            }
        }
    }

    /// Write `produce`'s data to `staging` and give it the synced part of
    /// `metadata`. Returns the temporary's path and the attributes it ended
    /// up with, or `None` for these where `set_file_metadata_on` still has
    /// to settle them: when the server refused or changed the time, or when
    /// the file needs another mode.
    fn fill_staging_on(
        &self,
        session: &mut Session,
        staging: Staging,
        metadata: crate::ForeignMetadata,
        policy: MetadataPolicy,
        produce: impl FnOnce(foldover_net::sftp::Chunks<'_>) -> io::Result<()>,
    ) -> io::Result<(Vec<u8>, Option<Attributes>)> {
        let Staging { handle, temporary } = staging;
        let times = synced_times(EntryKind::File, metadata, policy);
        let found = match session.write_closing(handle, &temporary, times, produce) {
            Ok(found) => found,
            Err(error) => {
                // A failed write may have left a partial file behind.
                let _ = session.remove_file(&temporary);
                self.forget_parent(&temporary);
                return Err(error);
            }
        };
        // A written temporary joined its parent's listing.
        self.note_added(&temporary);
        let settled = found.filter(|attributes| {
            times.is_none_or(|(_, modified)| attributes.modified() == Some(modified))
                && synced_mode(EntryKind::File, attributes, metadata, policy).is_none()
        });
        Ok((temporary, settled))
    }

    /// The version a staged file will have, from its attributes and the
    /// digest of the data written.
    fn staged_version_on(
        &self,
        session: &mut Session,
        remote: &[u8],
        digest: Digest,
        policy: MetadataPolicy,
    ) -> io::Result<EntryVersion> {
        file_version(&session.lstat(remote)?, digest, policy)
    }

    fn set_file_metadata_on(
        &self,
        session: &mut Session,
        remote: &[u8],
        digest: Digest,
        metadata: crate::ForeignMetadata,
        policy: MetadataPolicy,
    ) -> io::Result<EntryVersion> {
        match self.set_metadata_on(session, remote, EntryKind::File, metadata, policy)? {
            Some(attributes) => file_version(&attributes, digest, policy),
            // A successful SETSTAT contains no attributes. Read the final
            // stored state instead of assuming the server kept our values.
            None => self.staged_version_on(session, remote, digest, policy),
        }
    }

    /// Remove an unplaced temporary; a leftover only costs space.
    fn discard_on(&self, session: &mut Session, remote: &[u8]) {
        let _ = self.removed_file_on(session, remote);
    }

    /// Give an entry the synced part of `metadata`. Return the authoritative
    /// attributes only when nothing changed after their read.
    fn set_metadata_on(
        &self,
        session: &mut Session,
        remote: &[u8],
        kind: EntryKind,
        metadata: crate::ForeignMetadata,
        policy: MetadataPolicy,
    ) -> io::Result<Option<Attributes>> {
        let current = session.lstat(remote)?;
        let permissions = synced_mode(kind, &current, metadata, policy);
        let times = synced_times(kind, metadata, policy);
        if permissions.is_none() && times.is_none() {
            return Ok(Some(current));
        }
        session.set_attributes(
            remote,
            &Attributes {
                permissions,
                times,
                ..Attributes::default()
            },
        )?;
        Ok(None)
    }

    /// Create a folder at `path` with `permissions`, named composed.
    fn make_directory_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        permissions: u32,
    ) -> io::Result<()> {
        let remote = self.fresh_on(session, path.as_bytes());
        let made = session.make_directory(&remote, permissions);
        match &made {
            Ok(()) => self.note_added(&remote),
            Err(error) => {
                // SFTP reports an existing folder as a generic failure,
                // so a refusal is only definitive once lstat says the
                // folder really is absent.
                match session.lstat(&remote) {
                    // It is there after all; its spelling belongs in
                    // the view now.
                    Ok(existing) if existing.kind() == FileKind::Directory => {
                        self.note_added(&remote)
                    }
                    _ if Self::answered(error) => {}
                    // A lost answer may mean the folder exists after all.
                    _ => self.forget_parent(&remote),
                }
            }
        }
        made
    }

    /// Create a link beside `path` and return its server path.
    fn stage_link_on(
        &self,
        session: &mut Session,
        path: &[u8],
        target: &[u8],
    ) -> io::Result<Vec<u8>> {
        let temporary = self.beside_on(session, path);
        let made = session.symlink(target, &temporary);
        match &made {
            Ok(()) => self.note_added(&temporary),
            // A lost response may mean the link exists after all; a
            // definitive refusal changed nothing worth forgetting.
            Err(error) if !Self::answered(error) => self.forget_parent(&temporary),
            Err(_) => {}
        }
        made?;
        Ok(temporary)
    }

    /// Move a staged temporary to `path`. Creating never replaces, and
    /// names the entry composed beside the temporary; a replacement first
    /// sets the current entry aside and takes its spelling, as its folder
    /// lists it. Returns the placed entry's stat where the server gave one
    /// along with the rename.
    fn place_on(
        &self,
        session: &mut Session,
        temporary: &[u8],
        path: &SyncPath,
        replacing: Option<&Attributes>,
        run: &RunScope,
    ) -> Result<Option<Listed>, ApplyError> {
        let target = match replacing {
            Some(expected) => {
                let current = self.lookup_on(session, path)?;
                let Some((stored, _)) =
                    current.filter(|(_, current)| stat_key(current) == stat_key(expected))
                else {
                    let _ = self.removed_file_on(session, temporary);
                    return Err(ApplyError::DestinationChanged(path.clone()));
                };
                let target = self.listed_on(session, &stored);
                if let Err(error) = self.set_aside_on(session, &stored, path, run) {
                    let _ = self.removed_file_on(session, temporary);
                    return Err(error);
                }
                target
            }
            // A partial stages away from its folder; find it as stored.
            None if temporary.rsplitn(2, |byte| *byte == b'/').nth(1)
                == Some(self.remote(PARTIAL_DIRECTORY).as_slice()) =>
            {
                self.fresh_on(session, path.as_bytes())
            }
            None => {
                let folder = &temporary[..temporary
                    .iter()
                    .rposition(|byte| *byte == b'/')
                    .expect("temporaries are inside the root")];
                let name = path.components().last().expect("paths have a name");
                [folder, b"/".as_slice(), &spelling::compose(name)].concat()
            }
        };
        let observed_at = SystemTime::now();
        match self.renamed_and_listed_on(session, temporary, &target) {
            Ok(listed) => Ok(listed.map(|attributes| Listed {
                attributes,
                observed_at,
            })),
            Err(source) => {
                let _ = self.removed_file_on(session, temporary);
                Err(match self.attributes_on(session, path) {
                    Ok(Some(_)) => ApplyError::DestinationChanged(path.clone()),
                    _ => write_error(path, source),
                })
            }
        }
    }

    /// Move `path`, stored at `stored`, to the run's archive, creating its
    /// folders there, or delete it where the run keeps no archive. Only
    /// files and links come here: `remove` takes folders when empty, and
    /// `place` never replaces a folder, since a file meeting one is a type
    /// conflict.
    fn set_aside_on(
        &self,
        session: &mut Session,
        stored: &[u8],
        path: &SyncPath,
        run: &RunScope,
    ) -> Result<(), ApplyError> {
        if run.archiving() == Archiving::Off {
            return self
                .removed_file_on(session, stored)
                .map_err(|source| write_error(path, source));
        }
        let archived = run.archive_path(path)?;
        if let Some(parent) = archived.parent() {
            self.make_directories_on(session, parent.as_bytes(), PRIVATE_DIRECTORY)
                .map_err(|source| write_error(path, source))?;
        }
        self.renamed_on(session, stored, &self.remote(archived.as_bytes()))
            .map_err(|source| write_error(path, source))
    }

    /// Move the file or link at `from`, still `current`, to `to`, named
    /// composed as new names are and creating missing folders. The
    /// server's rename never replaces.
    pub fn move_entry(
        &self,
        from: &SyncPath,
        current: &ObservedEntry,
        to: &SyncPath,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ApplyError> {
        check_durability(run.options().durability(), from)?;
        let mut session = self.session_unless_cancelled(control)?;
        let (stored, attributes) = self
            .verified_at_on(
                &mut session,
                from,
                current,
                run.options().metadata(),
                control,
            )
            .map_err(|error| match error {
                ApplyError::Scan(ScanError::Changed(_)) => {
                    ApplyError::DestinationChanged(from.clone())
                }
                error => error,
            })?;
        if attributes.kind() == FileKind::Directory {
            return Err(ApplyError::Unsupported(from.clone()));
        }
        // Missing folders come composed, inside those that remain in the
        // spelling they have.
        if let Some(parent) = to.parent()
            && self.attributes_on(&mut session, &parent)?.is_none()
        {
            let folders = self.creatable_on(&mut session, parent.as_bytes());
            self.make_directories_on(&mut session, &folders, DEFAULT_DIRECTORY)
                .map_err(|source| write_error(to, source))?;
        }
        // Making folders took round trips: the entry must still be the one
        // verified, or the move would take a replacement.
        let still = self
            .lookup_on(&mut session, from)?
            .is_some_and(|(_, now)| stat_key(&now) == stat_key(&attributes));
        if !still {
            return Err(ApplyError::DestinationChanged(from.clone()));
        }
        // Resolve the target spelling on the same session that verified
        // the source, so the move never waits for another pooled guard.
        let target = self.fresh_on(&mut session, to.as_bytes());
        let moved = self.renamed_on(&mut session, &stored, &target);
        if let Err(source) = moved {
            return Err(match self.attributes_on(&mut session, to) {
                Ok(Some(_)) => ApplyError::DestinationChanged(to.clone()),
                _ => write_error(from, source),
            });
        }
        Ok(())
    }

    /// Archive the entry at `path` for this run, or delete it where the
    /// run keeps no archive; folders are removed only when empty.
    pub fn remove(
        &self,
        path: &SyncPath,
        current: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ApplyError> {
        check_durability(run.options().durability(), path)?;
        let mut session = self.session_unless_cancelled(control)?;
        let (remote, attributes) = self
            .verified_at_on(
                &mut session,
                path,
                current,
                run.options().metadata(),
                control,
            )
            .map_err(|error| match error {
                ApplyError::Scan(ScanError::Changed(_)) => {
                    ApplyError::DestinationChanged(path.clone())
                }
                error => error,
            })?;
        if attributes.kind() != FileKind::Directory {
            return self.set_aside_on(&mut session, &remote, path, run);
        }
        match session.remove_directory(&remote) {
            Ok(()) => {
                self.note_gone(&remote);
                Ok(())
            }
            Err(source) => match session.read_dir(&remote) {
                Ok(entries) if !entries.is_empty() => Err(ApplyError::NotEmpty(path.clone())),
                // The read failed too, so whether the folder is gone is
                // unknown; drop the view rather than keep trusting it.
                Err(_) => {
                    self.forget_tree(&remote);
                    Err(write_error(path, source))
                }
                Ok(_) => Err(write_error(path, source)),
            },
        }
    }

    /// Archive a temporary an interrupted write left behind, or delete it
    /// where the run keeps no archive.
    pub fn recover_leftover(
        &self,
        leftover: &SyncPath,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ApplyError> {
        check_durability(run.options().durability(), leftover)?;
        let mut session = self.session_unless_cancelled(control)?;
        self.set_aside_on(
            &mut session,
            &self.remote(leftover.as_bytes()),
            leftover,
            run,
        )
    }

    /// Give `path` new synced metadata; the content stays.
    fn update_metadata_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        kind: EntryKind,
        metadata: crate::ForeignMetadata,
        policy: MetadataPolicy,
    ) -> Result<(), ApplyError> {
        self.on_stored_with(session, path.as_bytes(), |session, remote| {
            self.set_metadata_on(session, remote, kind, metadata, policy)
        })
        .map(|_| ())
        .map_err(|source| write_error(path, source))
    }

    /// The metadata a copy to another system carries.
    pub(crate) fn foreign_metadata(attributes: &Attributes) -> crate::ForeignMetadata {
        crate::ForeignMetadata {
            permissions: attributes.permissions.unwrap_or(0) & PERMISSION_BITS,
            modified: modified(attributes),
        }
    }

    /// What a write that stored the regular file `version` at `path`
    /// left there, as the next observation would list it (ADR 0056): one
    /// LSTAT after placement. The observation is reported only when the
    /// listed stat carries size and time and yields `version` again; a
    /// failed or different stat only means the next run reads the file.
    pub(crate) fn written(
        &self,
        path: &SyncPath,
        version: EntryVersion,
        policy: MetadataPolicy,
        control: &mut impl FnMut() -> ScanControl,
    ) -> crate::Written {
        let unobserved = crate::Written::unobserved(version);
        if version.kind() != EntryKind::File {
            return unobserved;
        }
        let observed_at = SystemTime::now();
        let Ok(mut session) = self.session_unless_cancelled(control) else {
            return unobserved;
        };
        let Ok(Some(attributes)) = self.attributes_on(&mut session, path) else {
            return unobserved;
        };
        drop(session);
        Self::written_as(
            version,
            &Listed {
                attributes,
                observed_at,
            },
            policy,
        )
    }

    /// `written`, from the stat the placed file was `listed` with.
    fn written_as(
        version: EntryVersion,
        listed: &Listed,
        policy: MetadataPolicy,
    ) -> crate::Written {
        let unobserved = crate::Written::unobserved(version);
        let Listed {
            attributes,
            observed_at,
        } = *listed;
        let Some(size) = attributes.size.filter(|_| attributes.modified().is_some()) else {
            return unobserved;
        };
        let listed = observed(&attributes)
            .map(|listed| metadata_version(version.content(), &listed, policy))
            .ok();
        if attributes.kind() != FileKind::File || listed != Some(version) {
            return unobserved;
        }
        crate::Written::observed(ObservedEntry::new(
            version,
            Fingerprint::from_key(stat_key(&attributes), size, observed_at),
        ))
    }

    /// The version of an entry whose content is unchanged, from its
    /// current attributes.
    fn metadata_version_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        content: foldover_types::EntryContent,
        policy: MetadataPolicy,
    ) -> Result<EntryVersion, ApplyError> {
        let attributes = self
            .attributes_on(session, path)?
            .ok_or_else(|| ApplyError::DestinationChanged(path.clone()))?;
        Ok(metadata_version(content, &observed(&attributes)?, policy))
    }

    /// Permanently delete archived runs older than their expiry:
    /// `retention`, or longer for another pair's runs (`Pruning`).
    pub fn prune_archive(
        &self,
        retention: Duration,
        now: SystemTime,
        pruning: Pruning,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<u64, ApplyError> {
        if control() == ScanControl::Cancel {
            return Err(ScanError::Cancelled.into());
        }
        let mut session = self.session_unless_cancelled(control)?;
        // Data kept from stopped copies follows the same retention.
        self.prune_partials_on(&mut session, retention, now, control)?;
        let archive = self.remote(ARCHIVE_ROOT);
        let runs = match session.read_dir(&archive) {
            Ok(runs) => runs,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(io_error(error).into()),
        };
        let mut pruned = 0;
        for (name, attributes) in runs {
            let expired = parse_run(&name).is_some_and(|(started, owner)| {
                let expiry = pruning.expiry(owner, retention);
                now.duration_since(started).is_ok_and(|age| age > expiry)
            });
            if !expired || attributes.kind() != FileKind::Directory {
                continue;
            }
            self.remove_tree_on(
                &mut session,
                &[archive.as_slice(), b"/", &name].concat(),
                control,
            )?;
            pruned += 1;
        }
        Ok(pruned)
    }

    /// Remove staged partials not written to for longer than `retention`.
    fn prune_partials_on(
        &self,
        session: &mut Session,
        retention: Duration,
        now: SystemTime,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ApplyError> {
        let directory = self.remote(PARTIAL_DIRECTORY);
        let entries = match session.read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io_error(error).into()),
        };
        for (name, attributes) in entries {
            if control() == ScanControl::Cancel {
                return Err(ScanError::Cancelled.into());
            }
            let stale = now
                .duration_since(modified(&attributes))
                .is_ok_and(|age| age > retention);
            if attributes.kind() != FileKind::File
                || attributes.modified().is_none()
                || !stale
                || !managed_partial_name(&name)
            {
                continue;
            }
            match session.remove_file(&[directory.as_slice(), b"/", &name].concat()) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_error(error).into()),
            }
        }
        Ok(())
    }

    fn remove_tree_on(
        &self,
        session: &mut Session,
        remote: &[u8],
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ScanError> {
        let removed = (|| {
            if control() == ScanControl::Cancel {
                return Err(ScanError::Cancelled);
            }
            let entries = session.read_dir(remote).map_err(io_error)?;
            for (name, attributes) in entries {
                let child = [remote, b"/", &name].concat();
                if attributes.kind() == FileKind::Directory {
                    self.remove_tree_on(session, &child, control)?;
                } else {
                    if control() == ScanControl::Cancel {
                        return Err(ScanError::Cancelled);
                    }
                    session.remove_file(&child).map_err(io_error)?;
                }
            }
            if control() == ScanControl::Cancel {
                return Err(ScanError::Cancelled);
            }
            session.remove_directory(remote).map_err(io_error)
        })();
        match &removed {
            // A partial removal dropped every view it could have
            // touched; a complete one forgets them surgically.
            Ok(()) => self.note_gone_tree(remote),
            Err(_) => self.forget_tree(remote),
        }
        removed
    }

    /// Archived runs, newest first.
    pub fn archived_runs(&self) -> Result<Vec<ArchivedRun>, ScanError> {
        let entries = match self.session().read_dir(&self.remote(ARCHIVE_ROOT)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_error(error)),
        };
        let mut runs: Vec<ArchivedRun> = entries
            .into_iter()
            .filter_map(|(name, attributes)| {
                // Only directories are runs; a file or link carrying a
                // run's canonical name is unrelated content.
                if attributes.kind() != FileKind::Directory {
                    return None;
                }
                let started = archive_time(&name)?;
                Some(ArchivedRun::new(String::from_utf8(name).ok()?, started))
            })
            .collect();
        runs.sort_by(|left, right| {
            right
                .started()
                .cmp(&left.started())
                .then_with(|| right.name().cmp(left.name()))
        });
        Ok(runs)
    }

    /// Files and links `run` archived, in path order after `after`. Only
    /// the folders the page reaches are listed.
    pub fn archived_items(
        &self,
        run: &str,
        after: Option<&SyncPath>,
        limit: usize,
    ) -> Result<(Vec<ArchivedItem>, bool), ScanError> {
        archived_page(run, after, limit, |directory| {
            let entries = self
                .session()
                .read_dir(&self.remote(directory.as_bytes()))
                .map_err(|source| at(Some(directory), source))?;
            Ok(entries
                .into_iter()
                .map(|(name, attributes)| {
                    let found = match attributes.kind() {
                        FileKind::Directory => Found::Folder,
                        FileKind::File | FileKind::Symlink => Found::Item {
                            size: attributes.size.unwrap_or(0),
                        },
                        FileKind::Other => Found::Ignored,
                    };
                    (name, found)
                })
                .collect())
        })
    }

    /// Put an archived item back at its path, or beside it as
    /// `name (restored).ext` when that is taken. Returns where it went.
    pub fn put_back(&self, run: &str, path: &SyncPath) -> Result<SyncPath, ApplyError> {
        if path.components().any(protected) {
            return Err(ApplyError::Unsupported(path.clone()));
        }
        let folder = crate::local::archive::run_folder(run).ok_or(ScanError::UnknownArchiveRun)?;
        let archived = crate::local::archive::join(&folder, path.as_bytes())?;
        // Found in whichever spelling it is stored; that is what moves.
        let Some((stored, _)) = self.lookup(&archived)? else {
            return Err(ApplyError::NotArchived(path.clone()));
        };
        // A missing folder comes back composed, as new names do, inside
        // the folders that remain in the spelling they have.
        if let Some(parent) = path.parent()
            && self.attributes(&parent)?.is_none()
        {
            let folders = self.creatable(parent.as_bytes());
            self.make_directories(&folders, DEFAULT_DIRECTORY)
                .map_err(|source| write_error(path, source))?;
        }
        for attempt in 0..PUT_BACK_ATTEMPTS {
            let destination = match attempt {
                0 => path.clone(),
                attempt => sibling_name(path, RESTORED, attempt)?,
            };
            if self.attributes(&destination)?.is_some() {
                continue;
            }
            // Found before the session is held: finding it may use it.
            let target = self.fresh(destination.as_bytes());
            return self
                .renamed(&stored, &target)
                .map(|()| destination.clone())
                .map_err(|source| write_error(&destination, source));
        }
        Err(ApplyError::Occupied(path.clone()))
    }

    /// Copy the file or link at `path`, still `expected`, to a free name
    /// beside it labelled `from …`, dated by its modification day.
    pub fn keep_copy(
        &self,
        path: &SyncPath,
        expected: EntryVersion,
        from: &str,
        options: &foldover_types::PairOptions,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<SyncPath, ApplyError> {
        check_durability(options.durability(), path)?;
        let mut session = self.session_unless_cancelled(control)?;
        let changed = || ApplyError::SourceChanged(path.clone());
        let (_, attributes) = self.lookup_on(&mut session, path)?.ok_or_else(changed)?;
        if self.version_on(&mut session, path, &attributes, options.metadata(), control)?
            != expected
        {
            return Err(changed());
        }
        let label = format!("from {from}, {}", date_name(modified(&attributes)));
        let mut free = None;
        for attempt in 1..=PUT_BACK_ATTEMPTS {
            let candidate = sibling_name(path, &label, attempt)?;
            if self.attributes_on(&mut session, &candidate)?.is_none() {
                free = Some(candidate);
                break;
            }
        }
        let copy = free.ok_or_else(|| ApplyError::Occupied(path.clone()))?;
        let temporary = match attributes.kind() {
            FileKind::File => {
                // SFTP has no server-side copy, but the session can move
                // bounded chunks read-to-write: staging this way never
                // holds the whole file, however large it is.
                self.stage_copy_on(
                    &mut session,
                    path,
                    expected,
                    &attributes,
                    &copy,
                    options,
                    control,
                )?
            }
            FileKind::Symlink => {
                let target = self.read_link_on(&mut session, path)?;
                self.stage_link_on(&mut session, copy.as_bytes(), &target)
                    .map_err(|source| write_error(&copy, source))?
            }
            FileKind::Directory | FileKind::Other => {
                return Err(ApplyError::Unsupported(path.clone()));
            }
        };
        let target = self.fresh_on(&mut session, copy.as_bytes());
        let placed = self.renamed_on(&mut session, &temporary, &target);
        if let Err(source) = placed {
            let _ = self.removed_file_on(&mut session, &temporary);
            return Err(write_error(&copy, source));
        }
        Ok(copy)
    }

    /// Stream the file at `path`, still holding `attributes`, into a
    /// staged temporary beside `copy` and return its server path. One
    /// session guard keeps the copy's reads and writes in request order;
    /// the observer hashes each chunk and can cancel. The temporary is
    /// removed and every handle closed on any failure, and the source is
    /// re-stat'ed before the staged file is allowed to be published.
    #[allow(clippy::too_many_arguments)]
    fn stage_copy_on(
        &self,
        session: &mut Session,
        path: &SyncPath,
        expected: EntryVersion,
        attributes: &Attributes,
        copy: &SyncPath,
        options: &foldover_types::PairOptions,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Vec<u8>, ApplyError> {
        // `copy_data` needs the length up front; a file the server
        // cannot size cannot be copied bounded, which is honest rather
        // than an unbounded fallback.
        let size = attributes
            .size
            .ok_or_else(|| ApplyError::Unsupported(path.clone()))?;
        let (source_remote, _) = self
            .lookup_on(session, path)?
            .ok_or_else(|| ApplyError::SourceChanged(path.clone()))?;
        let temporary = self.beside_on(session, copy.as_bytes());
        let permissions = attributes.permissions.unwrap_or(DEFAULT_FILE) & PERMISSION_BITS;
        let mut hasher = blake3::Hasher::new();
        let mut cancelled = false;
        let copied = {
            let source = match session.open_read(&source_remote) {
                Ok(handle) => handle,
                Err(error) => return Err(at(Some(path), error).into()),
            };
            let staged = (|| -> io::Result<(u64, Attributes)> {
                let target = match session.create_new(&temporary, permissions) {
                    Ok(target) => target,
                    Err(error) => {
                        self.forget_parent(&temporary);
                        return Err(error);
                    }
                };
                self.note_added(&temporary);
                let copied = session.copy_data(&source, &target, size, &mut |chunk| {
                    if control() == ScanControl::Cancel {
                        cancelled = true;
                        return Err(io::Error::other("cancelled"));
                    }
                    hasher.update(chunk);
                    Ok(())
                });
                let closed = session.close(target);
                // Prove the source still holds its stat after its last
                // byte was read.
                let after = copied.is_ok().then(|| session.lstat(&source_remote));
                let bytes = copied.and_then(|count| closed.map(|()| count))?;
                let after = after.expect("a finished copy re-stats the source")?;
                Ok((bytes, after))
            })();
            let _ = session.close(source);
            staged
        };
        let (bytes, after) = match copied {
            Err(source) => {
                self.discard_on(session, &temporary);
                return Err(if cancelled {
                    ScanError::Cancelled.into()
                } else {
                    write_error(copy, source)
                });
            }
            Ok(pair) => pair,
        };
        if bytes != size || stat_key(&after) != stat_key(attributes) {
            self.discard_on(session, &temporary);
            return Err(ApplyError::SourceChanged(path.clone()));
        }
        let digest = Digest::from_bytes(*hasher.finalize().as_bytes());
        let stored = self
            .staged_version_on(session, &temporary, digest, options.metadata())
            .map_err(|source| {
                self.discard_on(session, &temporary);
                write_error(copy, source)
            })?;
        if stored.content() != expected.content() {
            self.discard_on(session, &temporary);
            return Err(ApplyError::SourceChanged(path.clone()));
        }
        self.set_metadata_on(
            session,
            &temporary,
            EntryKind::File,
            Self::foreign_metadata(attributes),
            options.metadata(),
        )
        .map_err(|source| {
            self.discard_on(session, &temporary);
            write_error(copy, source)
        })?;
        Ok(temporary)
    }

    /// Create every missing folder of `path` (raw, below the root).
    fn make_directories(&self, path: &[u8], permissions: u32) -> io::Result<()> {
        self.make_directories_on(&mut self.session(), path, permissions)
    }

    fn make_directories_on(
        &self,
        session: &mut Session,
        path: &[u8],
        permissions: u32,
    ) -> io::Result<()> {
        let archive_parent = path == ARCHIVE_ROOT
            || path
                .strip_prefix(ARCHIVE_ROOT)
                .is_some_and(|suffix| suffix.first() == Some(&b'/'));
        let mut prefix = Vec::new();
        for component in path.split(|byte| *byte == b'/') {
            if !prefix.is_empty() {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(component);
            let remote = self.remote(&prefix);
            // Archive parents usually already exist for the preceding sibling.
            // Stat first saves a refused MKDIR for each component, retaining
            // the path checks that a cached existence claim would omit.
            if archive_parent {
                match session.lstat(&remote) {
                    Ok(existing) if existing.kind() == FileKind::Directory => continue,
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            "Archive parent is not a directory",
                        ));
                    }
                    // Missing paths can be reported as generic FAILURE.
                    // Let MKDIR and its existing verification decide; a
                    // broken transport remains poisoned and cannot write.
                    Err(_) => {}
                }
            }
            if let Err(error) = session.make_directory(&remote, permissions) {
                // SFTP reports an existing folder as a generic failure.
                match session.lstat(&remote) {
                    Ok(existing) if existing.kind() == FileKind::Directory => {
                        self.note_added(&remote)
                    }
                    // A lost answer may mean the folder exists after
                    // all; a definitive refusal changed nothing.
                    _ => {
                        if !Self::answered(&error) {
                            self.forget_parent(&remote);
                        }
                        return Err(error);
                    }
                }
            } else {
                self.note_added(&remote);
            }
        }
        Ok(())
    }

    /// A small file below the root, or `None` when it is missing.
    fn read_small(&self, path: &[u8], limit: usize) -> Result<Option<Vec<u8>>, ScanError> {
        read_small_on(&mut self.session(), &self.remote(path), limit).map_err(io_error)
    }
}

/// The small file at `remote`, or `None` when it is missing.
fn read_small_on(
    session: &mut Session,
    remote: &[u8],
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let handle: Handle = match session.open_read(remote) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut content = Vec::new();
    let read = session.read_from_bounded(&handle, 0, limit as u64, &mut |chunk| {
        content.extend_from_slice(chunk);
        if content.len() > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "File too large"));
        }
        Ok(())
    });
    let _ = session.close(handle);
    read?;
    Ok(Some(content))
}

/// `produce`'s data in a new file at `remote`, removed again on failure.
fn write_new(
    session: &mut Session,
    remote: Vec<u8>,
    permissions: u32,
    produce: impl FnOnce(foldover_net::sftp::Chunks<'_>) -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let handle = session.create_new(&remote, permissions)?;
    let written = session.write_chunks(&handle, produce);
    let closed = session.close(handle);
    if let Err(error) = written.and(closed) {
        let _ = session.remove_file(&remote);
        return Err(error);
    }
    Ok(remote)
}

fn lock_path(file: LockFile) -> SyncPath {
    SyncPath::try_from(file.path()).expect("lease paths are valid")
}

/// Full durability cannot be promised over SFTP: namespace changes have
/// no protocol flush, so a write under it refuses rather than degrades.
pub(crate) fn check_durability(durability: Durability, path: &SyncPath) -> Result<(), ApplyError> {
    if durability == Durability::Full {
        return Err(ApplyError::DurabilityUnsupported(path.clone()));
    }
    Ok(())
}

/// `path`'s parent with a fresh temporary name, e.g. `docs/.foldover-tmp-…`.
/// A new temporary's name.
fn temporary_name() -> Vec<u8> {
    [
        TEMPORARY_PREFIX,
        uuid::Uuid::new_v4().simple().to_string().as_bytes(),
    ]
    .concat()
}

/// The digest and source-state names used by `claim_partial`, and the
/// temporary left if a server stopped during a default-mode query.
fn managed_partial_name(name: &[u8]) -> bool {
    let lower_hex = |bytes: &[u8]| {
        bytes
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    };
    if let Some(uuid) = name.strip_prefix(TEMPORARY_PREFIX) {
        return uuid.len() == 32
            && lower_hex(uuid)
            && uuid[12] == b'4'
            && matches!(uuid[16], b'8' | b'9' | b'a' | b'b');
    }
    let Some((digest, suffix)) = name.split_at_checked(blake3::OUT_LEN * 2) else {
        return false;
    };
    suffix.strip_prefix(b"-").is_some_and(|state| {
        state.len() == crate::local::SourceState::HEX_LEN && lower_hex(digest) && lower_hex(state)
    })
}

/// Classify one listing entry, recording exclusions. `Some` for an entry
/// that joins the observation, `None` for a protected, filtered, oversized
/// or unclassified name.
fn classify_listing_entry(
    directory: Option<&SyncPath>,
    name: &[u8],
    attributes: Attributes,
    filter: &Filter,
    previous: &Cache<'_>,
    observation: &mut Observation,
) -> Result<Option<(SyncPath, Attributes)>, ScanError> {
    let path = child_path(directory, name)?;
    let path = previous.key(&path).unwrap_or(path);
    if protected(name) {
        if temporary(name) {
            observation.leftovers.push(path);
        }
        return Ok(None);
    }
    let kind = attributes.kind();
    if filter.excludes(&path, kind == FileKind::Directory) {
        return Ok(None);
    }
    // Size and age exclusions come before sidecar classification, as in
    // local roots.
    if kind == FileKind::File {
        if filter.too_large(attributes.size.unwrap_or(0)) {
            observation.oversized.push(path);
            return Ok(None);
        }
        if filter.is_old(modified(&attributes)) {
            observation.old.push(path.clone());
        }
    }
    if name.starts_with(b"._") {
        observation.skip_error(ScanError::UnclassifiedSidecar(path))?;
        return Ok(None);
    }
    Ok(Some((path, attributes)))
}

/// The stored observation of the regular file at `path`, when `trust`
/// lets its listed stat prove it unchanged (ADR 0057). The stat must carry
/// both size and modification time: `stat_key` writes placeholders for
/// missing ones, which would match each other. Link targets are always
/// read: a same-length retarget can keep every listed field.
fn reusable(
    path: &SyncPath,
    attributes: &Attributes,
    previous: &Cache<'_>,
    trust: StatTrust,
) -> Option<std::sync::Arc<ObservedEntry>> {
    if trust != StatTrust::Reuse || attributes.kind() != FileKind::File {
        return None;
    }
    let (size, _) = attributes.size.zip(attributes.modified())?;
    let known = previous.get(path)?;
    if known.version().kind() != EntryKind::File {
        return None;
    }
    known
        .fingerprint()
        .proves_remote_unchanged(&stat_key(attributes), size, modified(attributes))
        .then_some(known)
}

/// The version of a file with `attributes` and the content `digest`.
fn file_version(
    attributes: &Attributes,
    digest: Digest,
    policy: MetadataPolicy,
) -> io::Result<EntryVersion> {
    let observed = observed(attributes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(entry_version(Payload::File(digest), &observed, policy))
}

/// The mode an entry with the `current` attributes must be given for the
/// synced part of `metadata`; `None` when it has it.
fn synced_mode(
    kind: EntryKind,
    current: &Attributes,
    metadata: crate::ForeignMetadata,
    policy: MetadataPolicy,
) -> Option<u32> {
    let mode = current.permissions.unwrap_or(0) & PERMISSION_BITS;
    let wanted = match policy.permissions() {
        Propagation::Sync => metadata.permissions & PERMISSION_BITS,
        Propagation::Ignore if kind == EntryKind::File => {
            if metadata.permissions & EXECUTE_BITS != 0 {
                mode | ((mode & 0o444) >> 2)
            } else {
                mode & !EXECUTE_BITS
            }
        }
        Propagation::Ignore => mode,
    };
    (wanted != mode).then_some(wanted)
}

/// The access and modification times an entry is given for the synced part
/// of `metadata`, if any.
fn synced_times(
    kind: EntryKind,
    metadata: crate::ForeignMetadata,
    policy: MetadataPolicy,
) -> Option<(u32, u32)> {
    let synced = policy.modification_times() == Propagation::Sync && kind == EntryKind::File;
    let seconds = whole_seconds(metadata.modified);
    synced.then_some((seconds, seconds))
}

/// Hand a file read `whole` to `sink` and return its digest, if its stat
/// is still the `expected` one.
fn deliver(
    path: &SyncPath,
    expected: &Attributes,
    whole: &WholeFile,
    control: &mut impl FnMut() -> ScanControl,
    sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> Result<Digest, ScanError> {
    if stat_key(&whole.after) != stat_key(expected) {
        return Err(ScanError::Changed(Some(path.clone())));
    }
    if control() == ScanControl::Cancel {
        return Err(ScanError::Cancelled);
    }
    if !whole.data.is_empty() {
        sink(&whole.data).map_err(|source| at(Some(path), source))?;
    }
    Ok(Digest::from_bytes(*blake3::hash(&whole.data).as_bytes()))
}

/// The observation of the entry at `path`, read as `version` since
/// `observed_at`.
fn settled(
    path: &SyncPath,
    attributes: &Attributes,
    version: EntryVersion,
    observed_at: SystemTime,
    previous: &Cache<'_>,
    trust: StatTrust,
) -> ObservedEntry {
    let key = stat_key(attributes);
    let size = attributes.size.unwrap_or(0);

    // Read again and found the same: the stored observation stands, so
    // the snapshot has nothing to rewrite for this entry. Only a regular
    // file where stats are trusted records the confirming read's time,
    // so a fingerprint too fresh or too old to trust can prove the file
    // next run (ADR 0057); folders and links are never proved by stat.
    if (trust == StatTrust::Read || attributes.kind() != FileKind::File)
        && let Some(known) = previous.get(path)
        && known.version() == version
        && known.fingerprint().same_stat(&key, size)
    {
        return known.as_ref().clone();
    }
    ObservedEntry::new(version, Fingerprint::from_key(key, size, observed_at))
}

/// The size of a regular file one READ can answer, or `None` for any
/// other entry.
fn small_size(attributes: &Attributes) -> Option<u32> {
    let size = u32::try_from(attributes.size?).ok()?;
    (attributes.kind() == FileKind::File && size <= SMALL_FILE_BYTES).then_some(size)
}

/// Keep what observing `path` found, or skip it when its error allows.
/// A skip also enters `unavailable`, so later paths below it are not read.
fn record(
    observation: &mut Observation,
    unavailable: &mut PathPrefixIndex,
    path: &SyncPath,
    entry: Result<ObservedEntry, ScanError>,
) -> Result<(), ScanError> {
    match entry {
        Ok(entry) => {
            observation.record(path.clone(), entry);
            Ok(())
        }
        Err(error) => {
            let issue = error.into_issue()?;
            unavailable.insert(&issue.path);
            observation.skip_issue(issue);
            Ok(())
        }
    }
}

fn stat_key(attributes: &Attributes) -> Vec<u8> {
    let mut key = b"sftp".to_vec();
    key.extend_from_slice(&attributes.size.unwrap_or(u64::MAX).to_le_bytes());
    key.extend_from_slice(&attributes.modified().unwrap_or(0).to_le_bytes());
    key.extend_from_slice(&attributes.permissions.unwrap_or(0).to_le_bytes());
    let (user, group) = attributes.owner.unwrap_or_default();
    key.extend_from_slice(&user.to_le_bytes());
    key.extend_from_slice(&group.to_le_bytes());
    key
}

fn modified(attributes: &Attributes) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::from(attributes.modified().unwrap_or(0)))
}

fn whole_seconds(time: SystemTime) -> u32 {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    u32::try_from(seconds).unwrap_or(u32::MAX)
}

/// The fields a version depends on. SFTP reports no extended attributes,
/// flags or ACLs, so none are tracked.
fn observed(attributes: &Attributes) -> Result<Observed<'static>, ScanError> {
    let kind = match attributes.kind() {
        FileKind::File => NodeKind::File,
        FileKind::Directory => NodeKind::Directory,
        FileKind::Symlink => NodeKind::Symlink,
        FileKind::Other => NodeKind::Other,
    };
    Ok(Observed {
        kind,
        permissions: attributes.permissions.unwrap_or(0),
        modified: modified(attributes),
        user_flags: None,
        attributes: Some(Vec::new()),
        access_control: None,
    })
}

fn io_error(source: io::Error) -> ScanError {
    ScanError::Io { path: None, source }
}

fn at(path: Option<&SyncPath>, source: io::Error) -> ScanError {
    ScanError::Io {
        path: path.cloned(),
        source,
    }
}

fn write_error(path: &SyncPath, source: io::Error) -> ApplyError {
    ApplyError::Write {
        path: path.clone(),
        source: source.into(),
    }
}

#[cfg(test)]
mod tests;
