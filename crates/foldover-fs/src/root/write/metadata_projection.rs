//! Measure the metadata an existing entry's filesystem would retain. Only
//! the held, unlinked probe receives the original mode or source metadata.

use rustix::fd::OwnedFd;

use super::{
    AtFlags, Destination, Dir, EntryMetadata, Mode, NodeKind, OFlags, PRIVATE_DIRECTORY_MODE,
    PRIVATE_FILE_MODE, PairOptions, Path, Root, SyncPath, UpdatedEntry, WriteError, metadata,
    open_flags, temporary_name,
};

impl Root {
    /// Apply the existing-entry metadata policy to an empty sibling on the
    /// original device. Its attributes can be compared with a held update
    /// when the destination represents the intended values differently.
    pub fn project_metadata(
        &self,
        path: &SyncPath,
        original: &EntryMetadata,
        source: &Root,
        source_expected: &EntryMetadata,
        options: &PairOptions,
    ) -> Result<UpdatedEntry, WriteError> {
        if original.kind() != source_expected.kind() {
            return Err(WriteError::Changed);
        }
        let source_file = source.open_observed(path, source_expected)?;
        let (parent, _) = self.parent_of(path)?;
        let probe = unlinked_sibling(&parent, original.kind())?;
        let observed = EntryMetadata::from_file(&probe)?;
        if observed.identity().device() != original.identity().device() {
            // A mount point's parent may use other metadata rules.
            return Err(WriteError::UnsupportedEntry);
        }
        if original.kind() == NodeKind::File && observed.links() != 0 {
            return Err(WriteError::Changed);
        }

        // apply_permissions can leave an existing mode alone. Starting at
        // the pre-update bits reproduces that decision, including set-ID.
        let original_mode = original.permissions() & 0o7777;
        seed_mode(&probe, original_mode, rustix::fs::fchmod)?;
        metadata::apply(
            &source_file,
            source_expected,
            &probe,
            Destination::Existing,
            options.metadata(),
        )?;
        if EntryMetadata::from_file(&source_file)? != *source_expected {
            return Err(WriteError::Changed);
        }
        Ok(UpdatedEntry(probe))
    }
}

fn seed_mode<'a>(
    probe: &'a OwnedFd,
    expected: u32,
    chmod: impl FnOnce(&'a OwnedFd, Mode) -> rustix::io::Result<()>,
) -> Result<(), WriteError> {
    chmod(probe, Mode::from_raw_mode(expected as _))?;
    // Some filesystems silently clear set-ID bits. Applying the policy from
    // a different starting mode cannot explain the existing entry's result.
    if EntryMetadata::from_file(probe)?.permissions() & 0o7777 != expected {
        return Err(WriteError::UnsupportedEntry);
    }
    Ok(())
}

struct ProbeName<'a> {
    parent: &'a Dir,
    name: &'a Path,
    flags: AtFlags,
    linked: bool,
}

impl Drop for ProbeName<'_> {
    fn drop(&mut self) {
        if self.linked {
            let _ = rustix::fs::unlinkat(self.parent, self.name, self.flags);
        }
    }
}

fn unlinked_sibling(parent: &Dir, kind: NodeKind) -> Result<OwnedFd, WriteError> {
    let name = temporary_name();
    let (file, flags) = match kind {
        NodeKind::File => {
            let file = rustix::fs::openat(
                parent,
                &name,
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                PRIVATE_FILE_MODE,
            )?;
            (Some(file), AtFlags::empty())
        }
        NodeKind::Directory => {
            rustix::fs::mkdirat(parent, &name, PRIVATE_DIRECTORY_MODE)?;
            (None, AtFlags::REMOVEDIR)
        }
        _ => return Err(WriteError::UnsupportedEntry),
    };
    let mut guard = ProbeName {
        parent,
        name: &name,
        flags,
        linked: true,
    };
    let file = match file {
        Some(file) => file,
        None => rustix::fs::openat(parent, &name, open_flags(kind), Mode::empty())?,
    };
    rustix::fs::unlinkat(parent, &name, flags)?;
    guard.linked = false;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use foldover_types::{Durability, MetadataPolicy, Propagation};

    const OPTIONS: PairOptions = PairOptions::new(
        MetadataPolicy::new(Propagation::Sync, Propagation::Sync, Propagation::Sync),
        Durability::Standard,
    );

    #[test]
    fn projection_refuses_a_mode_bit_dropped_by_the_filesystem() {
        let probe = tempfile::tempfile().unwrap().into();
        // A filesystem may report successful chmod while clearing set-group-ID.
        let result = seed_mode(&probe, 0o2640, |fd, requested| {
            rustix::fs::fchmod(fd, requested & !Mode::SGID)
        });
        assert_eq!(
            EntryMetadata::from_file(&probe).unwrap().permissions() & 0o7777,
            0o640
        );
        assert!(matches!(result, Err(WriteError::UnsupportedEntry)));
    }

    #[test]
    fn file_projection_strips_set_id_without_touching_payload_or_target() {
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let source_path = source_dir.path().join("entry");
        let target_path = target_dir.path().join("entry");
        fs::write(&source_path, b"contents must stay at source").unwrap();
        fs::write(&target_path, b"old contents").unwrap();
        #[cfg(target_os = "macos")]
        rustix::fs::fsetxattr(
            fs::File::open(&source_path).unwrap(),
            "com.apple.ResourceFork",
            b"fork contents",
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        fs::set_permissions(&source_path, fs::Permissions::from_mode(0o4751)).unwrap();
        fs::set_permissions(&target_path, fs::Permissions::from_mode(0o600)).unwrap();
        let source = Root::open(source_dir.path()).unwrap();
        let target = Root::open(target_dir.path()).unwrap();
        let path = SyncPath::try_from(b"entry".as_slice()).unwrap();
        let expected = source.metadata(&path).unwrap();
        let original = target.metadata(&path).unwrap();
        let projected = target
            .project_metadata(&path, &original, &source, &expected, &OPTIONS)
            .unwrap();
        let observed = EntryMetadata::from_file(&projected.0).unwrap();

        assert_eq!(observed.size(), 0);
        #[cfg(target_os = "macos")]
        assert_eq!(
            rustix::fs::fgetxattr_query(&projected.0, "com.apple.ResourceFork"),
            Err(rustix::io::Errno::NOATTR)
        );
        assert_eq!(observed.permissions() & 0o7777, 0o751);
        assert_eq!(observed.modified(), expected.modified());
        assert_eq!(source.metadata(&path).unwrap(), expected);
        assert_eq!(target.metadata(&path).unwrap(), original);
        assert_eq!(fs::read(&target_path).unwrap(), b"old contents");
        assert_eq!(fs::read_dir(target_dir.path()).unwrap().count(), 1);

        fs::write(source_path, b"changed").unwrap();
        assert!(matches!(
            target.project_metadata(&path, &original, &source, &expected, &OPTIONS),
            Err(WriteError::Changed)
        ));
        assert_eq!(fs::read_dir(target_dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn directory_projection_reproduces_existing_mode_on_an_unlinked_directory() {
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        for root in [&source_dir, &target_dir] {
            fs::create_dir(root.path().join("entry")).unwrap();
        }
        fs::set_permissions(
            source_dir.path().join("entry"),
            fs::Permissions::from_mode(0o751),
        )
        .unwrap();
        fs::set_permissions(
            target_dir.path().join("entry"),
            fs::Permissions::from_mode(0o1751),
        )
        .unwrap();
        let source = Root::open(source_dir.path()).unwrap();
        let target = Root::open(target_dir.path()).unwrap();
        let path = SyncPath::try_from(b"entry".as_slice()).unwrap();
        let expected = source.metadata(&path).unwrap();
        let original = target.metadata(&path).unwrap();
        let projected = target
            .project_metadata(&path, &original, &source, &expected, &OPTIONS)
            .unwrap();
        let observed = EntryMetadata::from_file(&projected.0).unwrap();
        assert_eq!(observed.kind(), NodeKind::Directory);
        assert_eq!(observed.permissions() & 0o7777, 0o1751);
        assert_eq!(target.metadata(&path).unwrap(), original);
        assert_eq!(fs::read_dir(target_dir.path()).unwrap().count(), 1);
    }
}
