use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, Metadata, MetadataExt, ReadDir};
use foldover_types::SyncPath;
use nix::fcntl::AtFlags;
use nix::sys::stat::{FileStat, SFlag, fstat, fstatat};
use rustix::fs::{Mode, OFlags};

use crate::{FilesystemFeatures, prevent_materialization};

mod content;
pub use content::{HashError, ObserveFileError};

// Compiled everywhere so its parsing is tested on every platform; only
// Linux asks it where a mount comes from.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod mountinfo;

mod extended;
pub use extended::{
    AccessControl, AttributeRole, CaptureRoles, ExtendedAttribute, ExtendedMetadata,
    MetadataCapture, MetadataReadError,
};

mod write;
pub use write::{
    Chunks, Displaced, ForeignMetadata, NativeMetadata, PARTIAL_MIN_BYTES, Placement, Resume,
    Staged, StagedFile, UpdatedEntry, WriteError,
};

const MAX_ROOT_ANCESTORS: usize = 4096;
// Darwin sys/stat.h defines this synthetic, read-only flag; libc omits it.
#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;
// Owner-set flags that describe the entry, not its storage or protection.
// Lock and append-only flags are local choices that would block later sync
// writes; compression, tracking and data-vault state are storage.
#[cfg(target_os = "macos")]
const USER_FLAGS: u32 = libc::UF_NODUMP | libc::UF_HIDDEN;

/// An opened root directory, independent of later changes to its ambient path.
/// This read-only surface does not establish mount availability, volume UUIDs
/// or permission to execute a sync. Endpoint policy still protects internal paths.
#[derive(Debug)]
pub struct Root {
    directory: Dir,
}

pub enum DirectoryScope<'a> {
    Root,
    At(&'a SyncPath),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootRelation {
    Same,
    Contains,
    Within,
    Disjoint,
}

/// Links `Root::relation_to_missing` follows before calling the path a
/// loop, as many as a lookup on macOS and Linux follows.
const MISSING_PATH_LINKS: usize = 32;

/// Where one pass over a missing path's ancestors got to.
enum Missing {
    Found(RootRelation),
    /// A link on the way points at nothing; the folder would be here.
    Link(PathBuf),
}

/// Whether accessing a directory can replace or remove its descendants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathScope {
    Entry,
    Subtree,
}

#[cfg(test)]
thread_local! {
    static DIRECTORY_COMPONENT_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ANCESTOR_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BEFORE_PATH_REVALIDATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// An observed dataless flag, not a guarantee against later eviction or reads
/// that materialize data. The latter requires an enforced host I/O policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataResidency {
    Materialized,
    Dataless,
    NotReported,
}

/// Device/inode identity within this observed filesystem session, not a volume UUID.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    pub fn device(self) -> u64 {
        self.device
    }

    pub fn inode(self) -> u64 {
        self.inode
    }

    fn from_cap(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntryMetadata {
    kind: NodeKind,
    size: u64,
    modified: SystemTime,
    changed: (i64, i64),
    identity: FileIdentity,
    residency: DataResidency,
    permissions: u32,
    owner: u32,
    group: u32,
    links: u64,
    flags: Option<u32>,
    created: Option<SystemTime>,
}

impl EntryMetadata {
    pub fn kind(&self) -> NodeKind {
        self.kind
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn modified(&self) -> SystemTime {
        self.modified
    }

    /// When the entry's data or attributes last changed, by its file
    /// system's clock; `None` when the stat's change time is no valid time.
    pub fn changed(&self) -> Option<SystemTime> {
        modified_time(self.changed.0, self.changed.1).ok()
    }

    pub fn identity(&self) -> FileIdentity {
        self.identity
    }

    pub fn data_residency(&self) -> DataResidency {
        self.residency
    }

    pub fn permissions(&self) -> u32 {
        self.permissions
    }

    pub fn owner(&self) -> u32 {
        self.owner
    }

    pub fn group(&self) -> u32 {
        self.group
    }

    pub fn links(&self) -> u64 {
        self.links
    }

    /// Native BSD flags; an unreported field is not an empty flag set.
    pub fn flags(&self) -> Option<u32> {
        self.flags
    }

    pub fn created(&self) -> Option<SystemTime> {
        self.created
    }

    /// Every observed field in a stable byte form, so equal keys mean equal
    /// observations across processes. Persisted to skip unchanged entries.
    pub fn stat_key(&self) -> Vec<u8> {
        let mut key = Vec::with_capacity(STAT_KEY_BYTES);
        // Earlier regular-file and directory keys could be paired with a
        // version the destination never confirmed after a write (ADR 0056).
        key.push(match self.kind {
            NodeKind::File => 5,
            NodeKind::Directory => 6,
            NodeKind::Symlink => 3,
            NodeKind::Other => 4,
        });
        key.extend_from_slice(&self.size.to_le_bytes());
        push_time(&mut key, Some(self.modified));
        key.extend_from_slice(&self.changed.0.to_le_bytes());
        key.extend_from_slice(&self.changed.1.to_le_bytes());
        key.extend_from_slice(&self.identity.device.to_le_bytes());
        key.extend_from_slice(&self.identity.inode.to_le_bytes());
        key.push(match self.residency {
            DataResidency::Materialized => 1,
            DataResidency::Dataless => 2,
            DataResidency::NotReported => 3,
        });
        key.extend_from_slice(&self.permissions.to_le_bytes());
        key.extend_from_slice(&self.owner.to_le_bytes());
        key.extend_from_slice(&self.group.to_le_bytes());
        key.extend_from_slice(&self.links.to_le_bytes());
        match self.flags {
            None => key.push(0),
            Some(flags) => {
                key.push(1);
                key.extend_from_slice(&flags.to_le_bytes());
            }
        }
        push_time(&mut key, self.created);
        key
    }

    /// Size, modification time, change time and inode, identifying a source
    /// for resumed uploads on filesystems with reliable change times. It
    /// leaves out the device, which is numbered again whenever a volume is
    /// mounted, so an untouched file keeps this key across a restart.
    pub fn data_key(&self) -> Vec<u8> {
        let mut key = Vec::new();
        key.extend_from_slice(&self.size.to_le_bytes());
        push_time(&mut key, Some(self.modified));
        key.extend_from_slice(&self.changed.0.to_le_bytes());
        key.extend_from_slice(&self.changed.1.to_le_bytes());
        key.extend_from_slice(&self.identity.inode.to_le_bytes());
        key
    }

    /// Flags an owner sets on the entry itself; `None` when flags are unreported.
    pub fn user_flags(&self) -> Option<u32> {
        self.flags.map(user_flags)
    }

    /// Transparently compressed: compression xattrs then hold storage, not data.
    pub fn is_compressed(&self) -> bool {
        self.flags.is_some_and(compressed)
    }

    fn from_file(file: &impl AsFd) -> io::Result<Self> {
        Self::from_stat(fstat(file)?)
    }

    fn at(parent: &Dir, name: &Path) -> io::Result<Self> {
        Self::from_stat(fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?)
    }

    fn from_stat(stat: FileStat) -> io::Result<Self> {
        // Match std metadata's sign extension of Darwin's 32-bit dev_t.
        #[allow(clippy::unnecessary_cast)]
        let device = stat.st_dev as u64;
        #[allow(clippy::unnecessary_cast)]
        let permissions = (stat.st_mode as u32) & (nix::sys::stat::Mode::all().bits() as u32);
        #[allow(clippy::unnecessary_cast)]
        let links = stat.st_nlink as u64;
        let kind = match SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT {
            SFlag::S_IFLNK => NodeKind::Symlink,
            SFlag::S_IFDIR => NodeKind::Directory,
            SFlag::S_IFREG => NodeKind::File,
            _ => NodeKind::Other,
        };
        Ok(Self {
            kind,
            size: u64::try_from(stat.st_size).map_err(|_| invalid_metadata())?,
            modified: modified_time(stat.st_mtime, stat.st_mtime_nsec)?,
            changed: (stat.st_ctime, stat.st_ctime_nsec),
            identity: FileIdentity {
                device,
                inode: stat.st_ino,
            },
            residency: data_residency(&stat),
            permissions,
            owner: stat.st_uid,
            group: stat.st_gid,
            links,
            flags: file_flags(&stat),
            created: creation_time(&stat)?,
        })
    }
}

fn modified_time(seconds: i64, nanoseconds: i64) -> io::Result<SystemTime> {
    let nanoseconds = u32::try_from(nanoseconds).map_err(|_| invalid_metadata())?;
    if u128::from(nanoseconds) >= Duration::from_secs(1).as_nanos() {
        return Err(invalid_metadata());
    }
    let duration = Duration::from_secs(seconds.unsigned_abs());
    let whole = if seconds < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(duration)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(duration)
    };
    whole
        .and_then(|time| time.checked_add(Duration::from_nanos(u64::from(nanoseconds))))
        .ok_or_else(invalid_metadata)
}

/// Upper bound of `stat_key`'s length, to avoid reallocation.
const STAT_KEY_BYTES: usize = 128;

/// Absent, or a signed seconds/nanoseconds pair, so pre-1970 times stay exact.
fn push_time(key: &mut Vec<u8>, time: Option<SystemTime>) {
    let Some(time) = time else {
        key.push(0);
        return;
    };
    let (sign, duration) = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => (1, after),
        Err(before) => (2, before.duration()),
    };
    key.push(sign);
    key.extend_from_slice(&duration.as_secs().to_le_bytes());
    key.extend_from_slice(&duration.subsec_nanos().to_le_bytes());
}

fn invalid_metadata() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid filesystem metadata")
}

#[cfg(target_os = "macos")]
fn file_flags(stat: &FileStat) -> Option<u32> {
    Some(stat.st_flags)
}

#[cfg(not(target_os = "macos"))]
fn file_flags(_: &FileStat) -> Option<u32> {
    None
}

#[cfg(target_os = "macos")]
fn user_flags(flags: u32) -> u32 {
    flags & USER_FLAGS
}

// Only Darwin reports flags, so these are unreachable elsewhere.
#[cfg(not(target_os = "macos"))]
fn user_flags(flags: u32) -> u32 {
    flags
}

#[cfg(target_os = "macos")]
fn compressed(flags: u32) -> bool {
    flags & libc::UF_COMPRESSED != 0
}

#[cfg(not(target_os = "macos"))]
fn compressed(_: u32) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn creation_time(stat: &FileStat) -> io::Result<Option<SystemTime>> {
    modified_time(stat.st_birthtime, stat.st_birthtime_nsec).map(Some)
}

#[cfg(not(target_os = "macos"))]
fn creation_time(_: &FileStat) -> io::Result<Option<SystemTime>> {
    Ok(None)
}

#[cfg(target_os = "macos")]
fn data_residency(stat: &FileStat) -> DataResidency {
    if stat.st_flags & SF_DATALESS != 0 {
        return DataResidency::Dataless;
    }
    DataResidency::Materialized
}

#[cfg(not(target_os = "macos"))]
fn data_residency(_: &FileStat) -> DataResidency {
    DataResidency::NotReported
}

#[derive(Debug)]
pub struct DirectoryEntry {
    name: Vec<u8>,
    metadata: EntryMetadata,
}

struct DirectoryEntries {
    directory: Dir,
    entries: Option<ReadDir>,
}

impl Iterator for DirectoryEntries {
    type Item = io::Result<DirectoryEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.as_ref()?;
        // Iterators can move between threads after creation. Enforce policy on
        // the thread that actually enumerates, before readdir or metadata I/O.
        if let Err(error) = prevent_materialization() {
            self.entries = None;
            return Some(Err(error));
        }
        let Some(entry) = self.entries.as_mut()?.next() else {
            self.entries = None;
            return None;
        };
        Some(entry.and_then(|entry| {
            let name = entry.file_name();
            Ok(DirectoryEntry {
                metadata: EntryMetadata::at(&self.directory, Path::new(&name))?,
                name: name.into_vec(),
            })
        }))
    }
}

impl DirectoryEntry {
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn metadata(&self) -> &EntryMetadata {
        &self.metadata
    }
}

/// What holds a root's volume, which sets how many writes it takes at
/// once (PLAN.md §4.9).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Medium {
    SolidState,
    /// A spinning disk, which loses speed to every extra stream.
    Rotational,
    /// A share mounted from another computer.
    Network,
    /// Not reported, as by disk images and some USB enclosures.
    Unknown,
}

/// A NUL-terminated C string field, such as `statfs`'s names.
#[cfg(target_os = "macos")]
fn field_text(field: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = field
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| byte.to_ne_bytes()[0])
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The medium Linux reports for block device `major:minor`. A partition's
/// queue is its disk's: `/sys/dev/block/8:1` links to `…/sda/sda1`.
#[cfg(target_os = "linux")]
fn block_medium(major: u32, minor: u32) -> Medium {
    let device = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
    for queue in ["queue/rotational", "../queue/rotational"] {
        match std::fs::read_to_string(device.join(queue))
            .as_deref()
            .map(str::trim)
        {
            Ok("0") => return Medium::SolidState,
            Ok("1") => return Medium::Rotational,
            _ => {}
        }
    }
    Medium::Unknown
}

/// A network volume's mount source as a URL: SMB and AFP report
/// `//user@server/share`, NFS `server:/export`, WebDAV a URL already.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn source_url(filesystem: &str, from: &str) -> Option<String> {
    match filesystem {
        "smbfs" => Some(format!("smb:{from}")),
        "afpfs" => Some(format!("afp:{from}")),
        "webdav" => Some(from.to_owned()),
        "nfs" => {
            let (server, export) = from.split_once(':')?;
            Some(format!("nfs://{server}{export}"))
        }
        _ => None,
    }
}

impl Root {
    /// Ambient authority is used only to select the root, never for descendants.
    pub fn open(path: &Path) -> io::Result<Self> {
        prevent_materialization()?;
        Ok(Self {
            directory: Dir::open_ambient_dir(path, cap_std::ambient_authority())?,
        })
    }

    /// Where the held root's volume is mounted from, as a URL, when it is a
    /// network share: `smb://alice@nas.local/Photos`. `None` for local
    /// volumes, and on systems that do not report it.
    pub fn network_source(&self) -> io::Result<Option<String>> {
        #[cfg(target_os = "macos")]
        {
            let stat = rustix::fs::fstatfs(&self.directory)?;
            Ok(source_url(
                &field_text(&stat.f_fstypename),
                &field_text(&stat.f_mntfromname),
            ))
        }
        // A mounted share or another computer's folder on Linux. Reading
        // procfs cannot touch the mounted filesystem, so a share whose
        // server is gone cannot stall the question.
        #[cfg(target_os = "linux")]
        {
            Ok(mountinfo::network_source(&self.directory))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        Ok(None)
    }

    /// What holds the root's volume: a share, else the disk it is mounted
    /// from, e.g. `/dev/disk3s5`.
    pub fn medium(&self) -> io::Result<Medium> {
        if self.network_source()?.is_some() {
            return Ok(Medium::Network);
        }
        #[cfg(target_os = "macos")]
        {
            let stat = rustix::fs::fstatfs(&self.directory)?;
            let from = field_text(&stat.f_mntfromname);
            Ok(from
                .strip_prefix("/dev/")
                .map_or(Medium::Unknown, crate::medium::of_disk))
        }
        #[cfg(target_os = "linux")]
        {
            // Where procfs does not answer, a share's magic says network
            // before any block device does: NFS and SMB mounts have no
            // `/sys` queue to read a medium from.
            const NETWORK_MAGICS: [u32; 3] = [
                0x6969,      // NFS_SUPER_MAGIC
                0xff53_4d42, // CIFS_MAGIC_NUMBER
                0xfe53_4d42, // SMB2_SUPER_MAGIC
            ];
            let filesystem = rustix::fs::fstatfs(&self.directory)?.f_type as u32;
            if NETWORK_MAGICS.contains(&filesystem) {
                return Ok(Medium::Network);
            }
            let device = rustix::fs::fstat(&self.directory)?.st_dev;
            Ok(block_medium(
                rustix::fs::major(device),
                rustix::fs::minor(device),
            ))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        Ok(Medium::Unknown)
    }

    /// Bytes an unprivileged writer can still use on the held root's volume.
    pub fn available_space(&self) -> io::Result<u64> {
        let stat = rustix::fs::fstatvfs(&self.directory)?;
        Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
    }

    pub fn root_metadata(&self) -> io::Result<EntryMetadata> {
        prevent_materialization()?;
        EntryMetadata::from_file(&self.directory)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            directory: self.directory.try_clone()?,
        })
    }

    /// Observe the held root's filesystem UUID without following its ambient
    /// path. Missing platform/filesystem support is not a persistent identity.
    /// Mount continuity and endpoint identity still require separate gates.
    pub fn volume_uuid(&self) -> io::Result<Option<uuid::Uuid>> {
        prevent_materialization()?;
        #[cfg(target_os = "macos")]
        {
            self.inspect_volume(crate::volume::uuid)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(None)
        }
    }

    /// Read the held volume's declarations. Missing declarations are unknown;
    /// this does not test copy/rename fidelity or authorize filesystem writes.
    pub fn filesystem_features(&self) -> io::Result<FilesystemFeatures> {
        prevent_materialization()?;
        #[cfg(target_os = "macos")]
        {
            self.inspect_volume(crate::volume::filesystem_features)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(FilesystemFeatures::default())
        }
    }

    #[cfg(target_os = "macos")]
    fn inspect_volume<T>(&self, inspect: impl FnOnce(&Dir) -> io::Result<T>) -> io::Result<T> {
        let device = crate::volume::real_device(&self.directory)?;
        let mut directory = self.directory.try_clone()?;
        let mut visited = HashSet::new();
        for _ in 0..MAX_ROOT_ANCESTORS {
            let identity = FileIdentity::from_cap(&directory.dir_metadata()?);
            if !visited.insert(identity) {
                return Err(io::Error::other(
                    "Volume ancestry changed or contains a cycle",
                ));
            }
            let parent = directory.open_parent_dir(cap_std::ambient_authority())?;
            let parent_device = crate::volume::real_device(&parent)?;
            let parent_identity = FileIdentity::from_cap(&parent.dir_metadata()?);
            if parent_device != device || parent_identity == identity {
                // Volume attributes require the physical mount root. Real
                // device IDs prevent APFS volume groups from hiding its edge.
                let observation = inspect(&directory)?;
                if crate::volume::real_device(&self.directory)? != device {
                    return Err(io::Error::other(
                        "Root volume changed during identity lookup",
                    ));
                }
                return Ok(observation);
            }
            directory = parent;
        }
        Err(io::Error::other(
            "Volume ancestry exceeds the verification limit",
        ))
    }

    /// Compare held directories, including selected symlink/case aliases.
    /// This observes current ancestry; callers must recheck before executing.
    pub fn relation_to(&self, other: &Self) -> io::Result<RootRelation> {
        let left = self.root_metadata()?.identity();
        let right = other.root_metadata()?.identity();
        if left == right {
            return Ok(RootRelation::Same);
        }
        if other.has_ancestor(left)? {
            return Ok(RootRelation::Contains);
        }
        if self.has_ancestor(right)? {
            return Ok(RootRelation::Within);
        }
        Ok(RootRelation::Disjoint)
    }

    /// How this root nests with `path` while nothing is there, e.g. its
    /// disk or share is not mounted. The deepest ancestor of `path` that
    /// exists is compared by held identity, as `relation_to` does, so no
    /// spelling of it evades the check. This root holds `path` when it is
    /// that ancestor or above it. Anything else is beside `path`: the
    /// first missing name is in no folder, so this root cannot be inside
    /// it. A link on the way whose target is missing is followed, since
    /// the folder would be where it points. Should `path` be back, the
    /// real relation is returned. A folder compared that cannot be read
    /// is an error, so callers fail closed (ADR 0048).
    pub fn relation_to_missing(&self, path: &Path) -> io::Result<RootRelation> {
        let mut path = path.to_path_buf();
        // As many links as the kernel follows in one lookup.
        for _ in 0..MISSING_PATH_LINKS {
            match self.missing_step(&path)? {
                Missing::Found(relation) => return Ok(relation),
                Missing::Link(target) => path = target,
            }
        }
        Err(io::Error::from_raw_os_error(
            rustix::io::Errno::LOOP.raw_os_error(),
        ))
    }

    /// One pass of `relation_to_missing` over `path`'s ancestors: the
    /// relation, or the path to follow when a link on the way dangles.
    fn missing_step(&self, path: &Path) -> io::Result<Missing> {
        for (depth, ancestor) in path.ancestors().enumerate() {
            let existing = match Self::open(ancestor) {
                Ok(existing) => existing,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    // A name that is a link to nothing: the folder would
                    // be at its target, with the rest of `path` below it.
                    if let Ok(target) = std::fs::read_link(ancestor) {
                        let parent = ancestor.parent().unwrap_or(Path::new("/"));
                        let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
                        return Ok(Missing::Link(parent.join(target).join(rest)));
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            // ADR 0048: a folder that cannot be read is not compared. macOS
            // opens folders for reading, but cap-std holds them by `O_PATH`
            // on Linux, which also opens one that only allows search.
            // Reopening it to read refuses the same folders on both.
            rustix::fs::openat(
                &existing.directory,
                c".",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let relation = self.relation_to(&existing)?;
            if depth == 0 {
                return Ok(Missing::Found(relation));
            }
            return Ok(Missing::Found(match relation {
                RootRelation::Same | RootRelation::Contains => RootRelation::Contains,
                RootRelation::Within | RootRelation::Disjoint => RootRelation::Disjoint,
            }));
        }
        Ok(Missing::Found(RootRelation::Disjoint))
    }

    /// Whether a named path reaches `protected`, including aliases along its
    /// directory chain. A subtree access also reaches a protected descendant
    /// of the target itself. This is a fresh observation, not an execution lock.
    /// An unopenable component is left to the operation's own no-follow lookup;
    /// ancestry errors on an opened directory still fail the check.
    pub fn path_reaches(
        &self,
        path: &SyncPath,
        protected: &Self,
        scope: PathScope,
    ) -> io::Result<bool> {
        let protected_identity = protected.root_metadata()?.identity();
        if self.has_ancestor(protected_identity)? {
            return Ok(true);
        }
        let mut directory = self.try_clone()?;
        let mut checked = Vec::new();
        let mut components = path.components().peekable();
        while let Some(component) = components.next() {
            #[cfg(test)]
            DIRECTORY_COMPONENT_OPENS.update(|count| count + 1);
            let child = match directory
                .directory
                .open_dir_nofollow(Path::new(OsStr::from_bytes(component)))
            {
                Ok(child) => child,
                Err(_) => return self.revalidate_path(path, &checked),
            };
            directory = Self { directory: child };
            checked.push(directory.root_metadata()?.identity());
            // Every named ancestor is checked: a mount can enter and later
            // leave the protected tree. Keep these live per-call observations;
            // caching a previous path's decision would miss renamed state.
            if directory.has_ancestor(protected_identity)? {
                return Ok(true);
            }
            // Only replacing the target's subtree can displace protected state
            // below it. Reading an ancestor of state remains permitted.
            if components.peek().is_none()
                && scope == PathScope::Subtree
                && protected.has_ancestor(directory.root_metadata()?.identity())?
            {
                return Ok(true);
            }
        }
        self.revalidate_path(path, &checked)
    }

    fn revalidate_path(&self, path: &SyncPath, checked: &[FileIdentity]) -> io::Result<bool> {
        #[cfg(test)]
        if let Some(checkpoint) = BEFORE_PATH_REVALIDATION.with(|hook| hook.borrow_mut().take()) {
            checkpoint();
        }
        // A checked parent may have been renamed while deeper names were
        // visited through its held handle. Rewalk once from the selected root
        // so those detached handles cannot approve a replacement namespace.
        // This remains an observation; the operation still checks freshness.
        prevent_materialization()?;
        let mut directory = self.directory.try_clone()?;
        for (component, expected) in path.components().zip(checked) {
            #[cfg(test)]
            DIRECTORY_COMPONENT_OPENS.update(|count| count + 1);
            directory = directory.open_dir_nofollow(Path::new(OsStr::from_bytes(component)))?;
            if FileIdentity::from_cap(&directory.dir_metadata()?) != *expected {
                return Err(io::Error::other(
                    "Directory changed during protected path check",
                ));
            }
        }
        Ok(false)
    }

    /// Hold a descendant directory without following any symlink component.
    pub fn open_directory(&self, path: &SyncPath) -> io::Result<Self> {
        Ok(Self {
            directory: self.directory_at(path)?,
        })
    }

    /// Does not follow leaf or intermediate symlinks. Errors remain errors,
    /// including disappearing entries; callers must not turn them into empty scans.
    pub fn metadata(&self, path: &SyncPath) -> io::Result<EntryMetadata> {
        let (parent, name) = self.parent_of(path)?;
        EntryMetadata::at(&parent, &name)
    }

    /// Return the link's exact target bytes, including absolute/dangling targets,
    /// without resolving them.
    pub fn read_link(&self, path: &SyncPath) -> io::Result<Vec<u8>> {
        let (parent, name) = self.parent_of(path)?;
        Ok(parent.read_link_contents(name)?.into_os_string().into_vec())
    }

    /// Enumerate one directory. Iteration and metadata failures are explicit.
    /// Filtering and recursion belong to the endpoint, not this driver.
    pub fn entries(
        &self,
        scope: DirectoryScope<'_>,
    ) -> io::Result<impl Iterator<Item = io::Result<DirectoryEntry>> + use<>> {
        prevent_materialization()?;
        let directory = match scope {
            DirectoryScope::Root => self.directory.try_clone()?,
            DirectoryScope::At(path) => self.directory_at(path)?,
        };
        Ok(DirectoryEntries {
            entries: Some(directory.entries()?),
            directory,
        })
    }

    fn has_ancestor(&self, target: FileIdentity) -> io::Result<bool> {
        let mut directory = self.directory.try_clone()?;
        let mut visited = HashSet::new();
        for _ in 0..MAX_ROOT_ANCESTORS {
            #[cfg(test)]
            ANCESTOR_PROBES.update(|count| count + 1);
            let identity = FileIdentity::from_cap(&directory.dir_metadata()?);
            if identity == target {
                return Ok(true);
            }
            if !visited.insert(identity) {
                return Err(io::Error::other(
                    "Directory ancestry changed or contains a cycle",
                ));
            }
            // Ambient authority is confined to ancestor identity probes for root
            // selection. Parent handles never escape into sync traversal.
            let parent = directory.open_parent_dir(cap_std::ambient_authority())?;
            if FileIdentity::from_cap(&parent.dir_metadata()?) == identity {
                return Ok(false);
            }
            directory = parent;
        }
        Err(io::Error::other(
            "Directory ancestry exceeds the verification limit",
        ))
    }

    fn directory_at(&self, path: &SyncPath) -> io::Result<Dir> {
        prevent_materialization()?;
        let mut directory = self.directory.try_clone()?;
        // One component per open makes no-follow apply to every ancestor.
        for component in path.components() {
            #[cfg(test)]
            DIRECTORY_COMPONENT_OPENS.update(|count| count + 1);
            directory = directory.open_dir_nofollow(Path::new(OsStr::from_bytes(component)))?;
        }
        Ok(directory)
    }

    fn parent_of(&self, path: &SyncPath) -> io::Result<(Dir, PathBuf)> {
        prevent_materialization()?;
        let parent = match path.parent() {
            Some(parent) => self.directory_at(&parent)?,
            None => self.directory.try_clone()?,
        };
        let name = PathBuf::from(OsStr::from_bytes(path.file_name()));
        Ok((parent, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn path(bytes: &[u8]) -> SyncPath {
        SyncPath::try_from(bytes).unwrap()
    }

    #[test]
    fn network_volumes_report_where_they_are_mounted_from() {
        assert_eq!(
            source_url("smbfs", "//alice@nas.local/Photos").as_deref(),
            Some("smb://alice@nas.local/Photos")
        );
        assert_eq!(
            source_url("nfs", "nas:/export/media").as_deref(),
            Some("nfs://nas/export/media")
        );
        assert_eq!(source_url("apfs", "/dev/disk3s1"), None);

        let temporary = tempfile::tempdir().unwrap();
        let root = Root::open(temporary.path()).unwrap();
        assert_eq!(root.network_source().unwrap(), None);
    }

    #[test]
    fn local_volumes_report_a_disk_medium() {
        let temporary = tempfile::tempdir().unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let medium = root.medium().unwrap();
        // Runners' virtual disks may not say which they are.
        assert_ne!(medium, Medium::Network);
        eprintln!("medium of {}: {medium:?}", temporary.path().display());
        #[cfg(target_os = "macos")]
        assert_eq!(crate::medium::of_disk("no-such-disk"), Medium::Unknown);
        #[cfg(target_os = "linux")]
        assert_eq!(block_medium(0, u32::MAX), Medium::Unknown);
    }

    #[test]
    fn descriptor_and_relative_metadata_match_standard_observations() {
        use std::os::unix::fs::MetadataExt;

        let temporary = tempfile::tempdir().unwrap();
        let file = temporary.path().join("file");
        fs::write(&file, b"abc").unwrap();
        symlink("file", temporary.path().join("link")).unwrap();
        let root = Root::open(temporary.path()).unwrap();
        for (name, kind) in [
            (b"file".as_slice(), NodeKind::File),
            (b"link", NodeKind::Symlink),
        ] {
            let observed = root.metadata(&path(name)).unwrap();
            let standard =
                fs::symlink_metadata(temporary.path().join(OsStr::from_bytes(name))).unwrap();
            assert_eq!(observed.kind(), kind);
            assert_eq!(observed.size(), standard.len());
            assert_eq!(observed.modified(), standard.modified().unwrap());
            assert_eq!(observed.identity().device(), standard.dev());
            assert_eq!(observed.identity().inode(), standard.ino());
            assert_eq!(observed.owner(), standard.uid());
            assert_eq!(observed.group(), standard.gid());
            assert_eq!(observed.links(), standard.nlink());
            #[cfg(target_os = "macos")]
            {
                use std::os::macos::fs::MetadataExt;
                assert_eq!(observed.flags(), Some(standard.st_flags()));
                assert_eq!(observed.created(), Some(standard.created().unwrap()));
            }
            #[cfg(not(target_os = "macos"))]
            {
                assert_eq!(observed.flags(), None);
                assert_eq!(observed.created(), None);
            }
        }
        let descriptor = fs::File::open(file).unwrap();
        assert_eq!(
            EntryMetadata::from_file(&descriptor).unwrap(),
            root.metadata(&path(b"file")).unwrap()
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            root.root_metadata().unwrap().data_residency(),
            DataResidency::Materialized
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            root.root_metadata().unwrap().data_residency(),
            DataResidency::NotReported
        );
    }

    #[test]
    fn permissions_and_hard_link_topology_are_observed_without_content_changes() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("file");
        fs::write(&selected, b"unchanged").unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let before = root.metadata(&path(b"file")).unwrap();
        fs::set_permissions(&selected, fs::Permissions::from_mode(0o640)).unwrap();
        fs::hard_link(&selected, temporary.path().join("other")).unwrap();
        let after = root.metadata(&path(b"file")).unwrap();
        assert_eq!(after.permissions(), 0o640);
        assert_eq!(after.links(), before.links() + 1);
        assert_eq!(after.size(), before.size());
        assert_eq!(after.modified(), before.modified());
        assert_eq!(after.identity(), before.identity());
        assert_ne!(before, after);
    }

    #[test]
    fn invalid_stat_values_fail_and_pre_epoch_times_remain_exact() {
        let temporary = tempfile::tempfile().unwrap();
        let stat = fstat(&temporary).unwrap();
        let mut invalid = stat;
        invalid.st_size = -1;
        assert_eq!(
            EntryMetadata::from_stat(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let mut invalid = stat;
        invalid.st_mtime_nsec = -1;
        assert_eq!(
            EntryMetadata::from_stat(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let mut invalid = stat;
        invalid.st_mtime_nsec = Duration::from_secs(1).as_nanos() as i64;
        assert_eq!(
            EntryMetadata::from_stat(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            modified_time(-1, 500_000_000).unwrap(),
            SystemTime::UNIX_EPOCH - Duration::from_millis(500)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_flags_remain_part_of_the_observed_fingerprint() {
        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("file");
        fs::write(&selected, b"unchanged").unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let before = root.metadata(&path(b"file")).unwrap();
        assert!(
            std::process::Command::new("/usr/bin/chflags")
                .arg("hidden")
                .arg(&selected)
                .status()
                .unwrap()
                .success()
        );
        let after = root.metadata(&path(b"file")).unwrap();
        assert_eq!(after.flags().unwrap() & libc::UF_HIDDEN, libc::UF_HIDDEN);
        assert_eq!(before.modified(), after.modified());
        assert_ne!(before.flags(), after.flags());
        assert_ne!(before, after);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dataless_flag_is_captured_in_the_same_stat_as_file_identity() {
        let temporary = tempfile::tempfile().unwrap();
        let mut stat = fstat(&temporary).unwrap();
        stat.st_flags &= !SF_DATALESS;
        let materialized = EntryMetadata::from_stat(stat).unwrap();
        stat.st_flags |= SF_DATALESS;
        let dataless = EntryMetadata::from_stat(stat).unwrap();
        assert_eq!(materialized.data_residency(), DataResidency::Materialized);
        assert_eq!(dataless.data_residency(), DataResidency::Dataless);
        assert_eq!(materialized.identity(), dataless.identity());
        assert_ne!(materialized, dataless);
    }

    #[test]
    fn compares_physical_roots_without_name_prefix_assumptions() {
        let temporary = tempfile::tempdir().unwrap();
        fs::create_dir_all(temporary.path().join("one/child")).unwrap();
        fs::create_dir(temporary.path().join("one-more")).unwrap();
        symlink("one", temporary.path().join("alias")).unwrap();
        let one = Root::open(&temporary.path().join("one")).unwrap();
        let child = Root::open(&temporary.path().join("one/child")).unwrap();
        let alias = Root::open(&temporary.path().join("alias")).unwrap();
        let sibling = Root::open(&temporary.path().join("one-more")).unwrap();
        assert_eq!(one.relation_to(&alias).unwrap(), RootRelation::Same);
        assert_eq!(one.relation_to(&child).unwrap(), RootRelation::Contains);
        assert_eq!(child.relation_to(&alias).unwrap(), RootRelation::Within);
        assert_eq!(one.relation_to(&sibling).unwrap(), RootRelation::Disjoint);
        assert_eq!(sibling.relation_to(&one).unwrap(), RootRelation::Disjoint);
    }

    #[test]
    fn protected_path_checks_keep_namespace_walks_linear() {
        let temporary = tempfile::tempdir().unwrap();
        fs::create_dir_all(temporary.path().join("a/b/c/d/e/f")).unwrap();
        fs::write(temporary.path().join("a/b/c/d/e/f/file"), b"data").unwrap();
        fs::create_dir_all(
            temporary
                .path()
                .join("Library/Application Support/Foldover"),
        )
        .unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let state = Root::open(
            &temporary
                .path()
                .join("Library/Application Support/Foldover"),
        )
        .unwrap();
        let file = path(b"a/b/c/d/e/f/file");
        DIRECTORY_COMPONENT_OPENS.set(0);
        ANCESTOR_PROBES.set(0);

        assert!(!root.path_reaches(&file, &state, PathScope::Entry).unwrap());

        let opens = DIRECTORY_COMPONENT_OPENS.get();
        let probes = ANCESTOR_PROBES.get();
        eprintln!("protected path: {opens} component opens, {probes} ancestry probes");
        assert!(
            opens <= 2 * file.components().count(),
            "reopened {opens} components"
        );
    }

    #[test]
    fn protected_path_checks_reject_replaced_ancestors() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path();
        fs::create_dir_all(home.join("ordinary/b/c")).unwrap();
        fs::create_dir_all(home.join("state/b/c")).unwrap();
        fs::write(home.join("ordinary/b/c/file"), b"ordinary").unwrap();
        fs::write(home.join("state/b/c/file"), b"private").unwrap();
        let root = Root::open(home).unwrap();
        let state = Root::open(&home.join("state")).unwrap();
        let home = home.to_path_buf();
        BEFORE_PATH_REVALIDATION.set(Some(Box::new(move || {
            fs::rename(home.join("ordinary"), home.join("old")).unwrap();
            fs::rename(home.join("state"), home.join("ordinary")).unwrap();
        })));

        assert!(
            root.path_reaches(&path(b"ordinary/b/c/file"), &state, PathScope::Entry)
                .is_err()
        );
    }

    #[test]
    fn protected_paths_distinguish_entry_access_from_subtree_changes() {
        let temporary = tempfile::tempdir().unwrap();
        fs::create_dir_all(temporary.path().join("Library/Support/state/inside")).unwrap();
        fs::write(
            temporary
                .path()
                .join("Library/Support/state/inside/records"),
            b"private",
        )
        .unwrap();
        fs::write(temporary.path().join("Library/Support/neighbor"), b"keep").unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let state = Root::open(&temporary.path().join("Library/Support/state")).unwrap();

        for directory in [b"Library".as_slice(), b"Library/Support"] {
            assert!(
                !root
                    .path_reaches(&path(directory), &state, PathScope::Entry)
                    .unwrap()
            );
            assert!(
                root.path_reaches(&path(directory), &state, PathScope::Subtree)
                    .unwrap()
            );
        }
        for protected in [
            b"Library/Support/state".as_slice(),
            b"Library/Support/state/inside",
            b"Library/Support/state/inside/records",
            b"Library/Support/state/new/absent",
        ] {
            for scope in [PathScope::Entry, PathScope::Subtree] {
                assert!(root.path_reaches(&path(protected), &state, scope).unwrap());
            }
        }
        for scope in [PathScope::Entry, PathScope::Subtree] {
            assert!(
                !root
                    .path_reaches(&path(b"Library/Support/neighbor"), &state, scope)
                    .unwrap()
            );
        }
        let inside = Root::open(&temporary.path().join("Library/Support/state/inside")).unwrap();
        assert!(
            state
                .path_reaches(&path(b"inside/records"), &state, PathScope::Entry)
                .unwrap()
        );
        assert!(
            inside
                .path_reaches(&path(b"records"), &state, PathScope::Entry)
                .unwrap()
        );
    }

    #[test]
    fn protected_paths_recheck_a_moved_directory_without_caching() {
        let temporary = tempfile::tempdir().unwrap();
        fs::create_dir_all(temporary.path().join("state/inside")).unwrap();
        fs::create_dir(temporary.path().join("other")).unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let state = Root::open(&temporary.path().join("state")).unwrap();
        let other = path(b"other");
        assert!(
            !root
                .path_reaches(&other, &state, PathScope::Subtree)
                .unwrap()
        );

        fs::rename(
            temporary.path().join("state"),
            temporary.path().join("other/moved"),
        )
        .unwrap();

        assert!(
            root.path_reaches(&other, &state, PathScope::Subtree)
                .unwrap()
        );
        assert!(!root.path_reaches(&other, &state, PathScope::Entry).unwrap());
        assert!(
            root.path_reaches(&path(b"other/moved/inside"), &state, PathScope::Entry)
                .unwrap()
        );
    }

    #[test]
    fn a_missing_folder_is_held_only_by_roots_at_or_above_its_nearest_ancestor() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("parent/sibling/deeper")).unwrap();
        let missing = base.join("parent/disk/folder");
        let open = |path: &Path| Root::open(path).unwrap();
        // The nearest existing ancestor, and anything above it, would hold it.
        for holder in [base.join("parent"), base.clone()] {
            assert_eq!(
                open(&holder).relation_to_missing(&missing).unwrap(),
                RootRelation::Contains,
                "{holder:?}"
            );
        }
        // Beside it, below that ancestor, nothing can be inside it.
        for beside in [
            base.join("parent/sibling"),
            base.join("parent/sibling/deeper"),
        ] {
            assert_eq!(
                open(&beside).relation_to_missing(&missing).unwrap(),
                RootRelation::Disjoint,
                "{beside:?}"
            );
        }
        // An alias of the ancestor is seen through.
        let alias = base.join("alias");
        std::os::unix::fs::symlink(base.join("parent"), &alias).unwrap();
        assert_eq!(
            open(&base.join("parent"))
                .relation_to_missing(&alias.join("disk/folder"))
                .unwrap(),
            RootRelation::Contains
        );
        // A link to nothing is followed to where the folder would be:
        // not inside the folder holding the link, but at its target.
        let ejected = base.join("ejected");
        std::os::unix::fs::symlink(base.join("parent/disk"), &ejected).unwrap();
        assert_eq!(
            open(&base.join("parent"))
                .relation_to_missing(&ejected.join("folder"))
                .unwrap(),
            RootRelation::Contains
        );
        assert_eq!(
            open(&base.join("parent/sibling"))
                .relation_to_missing(&ejected.join("folder"))
                .unwrap(),
            RootRelation::Disjoint
        );
        let elsewhere = base.join("parent/sibling/away");
        std::os::unix::fs::symlink("/nonexistent-volume/photos", &elsewhere).unwrap();
        assert_eq!(
            open(&base.join("parent/sibling"))
                .relation_to_missing(&elsewhere)
                .unwrap(),
            RootRelation::Disjoint
        );
        let looped = base.join("looped");
        std::os::unix::fs::symlink(&looped, &looped).unwrap();
        assert!(open(&base).relation_to_missing(&looped).is_err());
        // A file where a folder would be is as missing as nothing.
        fs::write(base.join("parent/file"), b"").unwrap();
        assert_eq!(
            open(&base.join("parent/sibling"))
                .relation_to_missing(&base.join("parent/file/folder"))
                .unwrap(),
            RootRelation::Disjoint
        );
        // Once it is back, the relation is the real one.
        fs::create_dir_all(&missing).unwrap();
        assert_eq!(
            open(&missing).relation_to_missing(&missing).unwrap(),
            RootRelation::Same
        );
    }

    /// ADR 0048: a missing folder whose nearest existing ancestor cannot be
    /// read is not compared, so callers fail closed, on Linux as on macOS.
    #[test]
    fn a_missing_folder_behind_an_unreadable_ancestor_is_not_compared() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().canonicalize().unwrap();
        let locked = base.join("locked");
        fs::create_dir(&locked).unwrap();
        let root = Root::open(&base).unwrap();
        let missing = locked.join("disk/photos");
        // Searchable, so the folder is missing, but not readable.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o100)).unwrap();
        let compared = root.relation_to_missing(&missing);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            compared.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            root.relation_to_missing(&missing).unwrap(),
            RootRelation::Contains
        );
    }

    #[test]
    fn root_relations_follow_held_directories_after_moves() {
        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("selected");
        let container = temporary.path().join("container");
        fs::create_dir(&selected).unwrap();
        fs::create_dir(&container).unwrap();
        let held = Root::open(&selected).unwrap();
        let parent = Root::open(&container).unwrap();
        assert_eq!(held.relation_to(&parent).unwrap(), RootRelation::Disjoint);
        fs::rename(&selected, container.join("moved")).unwrap();
        fs::create_dir(&selected).unwrap();
        assert_eq!(held.relation_to(&parent).unwrap(), RootRelation::Within);
        assert_eq!(parent.relation_to(&held).unwrap(), RootRelation::Contains);
        let replacement = Root::open(&selected).unwrap();
        assert_eq!(
            held.relation_to(&replacement).unwrap(),
            RootRelation::Disjoint
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn an_unimplemented_volume_probe_keeps_all_features_unreported() {
        let temporary = tempfile::tempdir().unwrap();
        let root = Root::open(temporary.path()).unwrap();
        assert_eq!(
            root.filesystem_features().unwrap(),
            FilesystemFeatures::default()
        );
    }

    #[test]
    fn case_aliases_use_filesystem_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let selected = temporary.path().join("MixedCase");
        let alias = temporary.path().join("mixedcase");
        fs::create_dir(&selected).unwrap();
        let original = Root::open(&selected).unwrap();
        let home = Root::open(temporary.path()).unwrap();
        match Root::open(&alias) {
            Ok(alias) => {
                assert_eq!(original.relation_to(&alias).unwrap(), RootRelation::Same);
                assert!(
                    home.path_reaches(&path(b"mixedcase/new"), &original, PathScope::Entry)
                        .unwrap()
                );
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&alias).unwrap();
                let alias = Root::open(&alias).unwrap();
                assert_eq!(
                    original.relation_to(&alias).unwrap(),
                    RootRelation::Disjoint
                );
                assert!(
                    !home
                        .path_reaches(&path(b"mixedcase/new"), &original, PathScope::Entry)
                        .unwrap()
                );
            }
            Err(error) => panic!("Cannot probe case alias: {error}"),
        }
    }

    #[test]
    fn enumerates_metadata_without_following_leaf_links() {
        let temporary = tempfile::tempdir().unwrap();
        fs::write(temporary.path().join("file"), b"payload").unwrap();
        fs::create_dir(temporary.path().join("directory")).unwrap();
        symlink("file", temporary.path().join("link")).unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let entries = root
            .entries(DirectoryScope::Root)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.name().to_vec(), entry.metadata().kind())
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(entries.get(b"file".as_slice()), Some(&NodeKind::File));
        assert_eq!(
            entries.get(b"directory".as_slice()),
            Some(&NodeKind::Directory)
        );
        assert_eq!(entries.get(b"link".as_slice()), Some(&NodeKind::Symlink));
        assert_eq!(root.metadata(&path(b"file")).unwrap().size(), 7);
        assert_eq!(
            root.metadata(&path(b"link")).unwrap().kind(),
            NodeKind::Symlink
        );
    }

    #[test]
    fn rejects_intermediate_and_directory_symlinks() {
        let temporary = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"outside").unwrap();
        symlink(outside.path(), temporary.path().join("escape")).unwrap();
        fs::create_dir(temporary.path().join("inside")).unwrap();
        symlink("inside", temporary.path().join("alias")).unwrap();
        let root = Root::open(temporary.path()).unwrap();

        assert!(root.metadata(&path(b"escape/secret")).is_err());
        assert!(root.entries(DirectoryScope::At(&path(b"escape"))).is_err());
        assert!(root.entries(DirectoryScope::At(&path(b"alias"))).is_err());
        assert_eq!(
            root.read_link(&path(b"escape")).unwrap(),
            outside.path().as_os_str().as_bytes()
        );
    }

    #[test]
    fn preserves_dangling_link_targets_and_missing_entry_errors() {
        let temporary = tempfile::tempdir().unwrap();
        symlink("../missing", temporary.path().join("dangling")).unwrap();
        let root = Root::open(temporary.path()).unwrap();
        assert_eq!(root.read_link(&path(b"dangling")).unwrap(), b"../missing");
        assert_eq!(
            root.metadata(&path(b"missing")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn held_root_does_not_switch_to_a_replacement_ambient_path() {
        let temporary = tempfile::tempdir().unwrap();
        let original = temporary.path().join("root");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("file"), b"old").unwrap();
        let root = Root::open(&original).unwrap();
        let identity = root.root_metadata().unwrap().identity();
        fs::rename(&original, temporary.path().join("moved")).unwrap();
        fs::create_dir(&original).unwrap();
        fs::write(original.join("file"), b"replacement").unwrap();

        assert_eq!(root.root_metadata().unwrap().identity(), identity);
        assert_eq!(root.metadata(&path(b"file")).unwrap().size(), 3);
        assert_ne!(
            Root::open(&original)
                .unwrap()
                .root_metadata()
                .unwrap()
                .identity(),
            identity
        );
    }

    #[test]
    fn directory_iteration_owns_its_handle_after_root_drop() {
        let temporary = tempfile::tempdir().unwrap();
        fs::write(temporary.path().join("file"), b"payload").unwrap();
        let mut entries = {
            let root = Root::open(temporary.path()).unwrap();
            root.entries(DirectoryScope::Root).unwrap()
        };
        let entry = entries.next().unwrap().unwrap();
        assert_eq!(entry.name(), b"file");
        assert_eq!(entry.metadata().kind(), NodeKind::File);
        assert!(entries.next().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preserves_non_utf8_names() {
        let temporary = tempfile::tempdir().unwrap();
        fs::write(temporary.path().join(OsStr::from_bytes(b"\xff")), b"data").unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let entry = root
            .entries(DirectoryScope::Root)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(entry.name(), b"\xff");
        assert_eq!(root.metadata(&path(b"\xff")).unwrap().size(), 4);
    }

    #[test]
    fn stat_keys_change_with_any_observed_field() {
        let temporary = tempfile::tempdir().unwrap();
        let file = temporary.path().join("file");
        fs::write(&file, b"abc").unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let first = root.metadata(&path(b"file")).unwrap();
        assert_eq!(
            first.stat_key(),
            root.metadata(&path(b"file")).unwrap().stat_key()
        );
        assert!(first.stat_key().len() <= STAT_KEY_BYTES);

        // Same size and mtime, new ctime from the permission change.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(first.modified())
            .unwrap();
        let second = root.metadata(&path(b"file")).unwrap();
        assert_eq!(second.size(), first.size());
        assert_eq!(second.modified(), first.modified());
        assert_ne!(second.stat_key(), first.stat_key());
    }

    /// A write that leaves size and modification time as they were still
    /// moves the change time, and a file put in another's place has
    /// another inode.
    #[test]
    fn data_keys_change_with_every_write_to_the_file() {
        use std::io::{Seek, SeekFrom, Write};

        let temporary = tempfile::tempdir().unwrap();
        let file = temporary.path().join("file");
        fs::write(&file, b"abc").unwrap();
        let root = Root::open(temporary.path()).unwrap();
        let first = root.metadata(&path(b"file")).unwrap();
        assert_eq!(
            first.data_key(),
            root.metadata(&path(b"file")).unwrap().data_key()
        );

        // A coarse clock gives two changes within a tick one change time,
        // so the write repeats until the file system shows it.
        let second = (0..250)
            .find_map(|_| {
                let mut written = fs::File::options().write(true).open(&file).unwrap();
                written.seek(SeekFrom::Start(1)).unwrap();
                written.write_all(b"x").unwrap();
                written.set_modified(first.modified()).unwrap();
                drop(written);
                let second = root.metadata(&path(b"file")).unwrap();
                if second.data_key() == first.data_key() {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    return None;
                }
                Some(second)
            })
            .expect("the change time never moved");
        assert_eq!(second.size(), first.size());
        assert_eq!(second.modified(), first.modified());
        assert_eq!(second.identity(), first.identity());

        let other = temporary.path().join("other");
        fs::write(&other, b"axc").unwrap();
        fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(first.modified())
            .unwrap();
        fs::rename(&other, &file).unwrap();
        let third = root.metadata(&path(b"file")).unwrap();
        assert_ne!(third.identity().inode(), second.identity().inode());
        assert_ne!(third.data_key(), second.data_key());
    }
}
