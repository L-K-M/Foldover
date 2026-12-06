//! Executing one planned change on a local endpoint. Every operation first
//! proves that both sides still hold what the plan observed, then writes
//! through the driver's staged, no-loss primitives (ADR 0019).
//!
//! ```text
//! verify source ─▶ verify destination ─▶ stage ─▶ check staged content
//!                                      ─▶ recheck destination ─▶ place
//!                                      ─▶ archive what was displaced
//! ```

use std::sync::Arc;
use std::time::SystemTime;

use foldover_fs::{Displaced, EntryMetadata, Placement, WriteError};
use foldover_types::{
    EntryContent, EntryKind, EntryVersion, InvalidSyncPath, MetadataPolicy, PairId, PairOptions,
    SyncPath,
};

use super::archive::{ARCHIVE_ROOT, unique_run_name};
use super::{
    Fingerprint, LocalEndpoint, LocalEntry, NodeKind, ObservedEntry, Payload, ScanControl,
    ScanError, entry_version, metadata_version, observed,
};
use crate::Written;
use crate::pace::Pace;

/// What the plan observed on one side of a path.
#[derive(Clone, Copy, Debug)]
pub enum Expected<'a> {
    Absent,
    Present(&'a ObservedEntry),
}

/// Whether a run keeps what it replaces or removes in a folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Archiving {
    Kept,
    /// The folder holds no `.foldover` (PLAN.md §3.6): what is replaced
    /// or removed there is deleted, and no partial copy is kept.
    Off,
}

/// Where one run's displaced and removed entries go, and how it writes.
#[derive(Clone, Debug)]
pub struct RunScope {
    name: String,
    archive: SyncPath,
    options: PairOptions,
    archiving: Archiving,
    /// The pair's bandwidth limit, shared by every copy of the run and
    /// by both sides' views of it.
    pace: Option<Arc<Pace>>,
}

impl RunScope {
    /// A run of `pair`; the archive folder is named after `started`,
    /// the pair and a fresh unique ID, so pairs sharing a folder keep
    /// their runs apart and runs sharing a millisecond stay distinct.
    pub fn new(started: SystemTime, pair: PairId, options: PairOptions) -> Self {
        let name = unique_run_name(started, pair);
        let mut archive = ARCHIVE_ROOT.to_vec();
        archive.push(b'/');
        archive.extend_from_slice(name.as_bytes());
        Self {
            name,
            archive: SyncPath::try_from(archive).expect("run names are single path components"),
            pace: options
                .bandwidth_limit()
                .map(|bytes_per_second| Arc::new(Pace::new(bytes_per_second))),
            options,
            archiving: Archiving::Kept,
        }
    }

    /// The same run in a folder that keeps no archive: what it replaces
    /// or removes there is deleted.
    pub fn without_archive(self) -> Self {
        Self {
            archiving: Archiving::Off,
            ..self
        }
    }

    /// A run named by another Mac; None unless `name` is one folder name.
    pub(crate) fn named(name: &str, options: PairOptions) -> Option<Self> {
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return None;
        }
        let mut archive = ARCHIVE_ROOT.to_vec();
        archive.push(b'/');
        archive.extend_from_slice(name.as_bytes());
        // The asking Mac paces the data it sends or reads.
        Some(Self {
            name: name.to_owned(),
            archive: SyncPath::try_from(archive).ok()?,
            options,
            archiving: Archiving::Kept,
            pace: None,
        })
    }

    /// The run's folder under `.foldover/archive`.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn options(&self) -> &PairOptions {
        &self.options
    }

    pub(crate) fn archiving(&self) -> Archiving {
        self.archiving
    }

    pub(crate) fn pace(&self) -> Option<&Pace> {
        self.pace.as_deref()
    }

    pub(crate) fn archive_path(&self, path: &SyncPath) -> Result<SyncPath, InvalidSyncPath> {
        let mut bytes = self.archive.as_bytes().to_vec();
        bytes.push(b'/');
        bytes.extend_from_slice(path.as_bytes());
        SyncPath::try_from(bytes)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error("Write failed at {path:?}: {source}")]
    Write {
        path: SyncPath,
        #[source]
        source: WriteError,
    },
    #[error("Source changed since the preview: {0:?}")]
    SourceChanged(SyncPath),
    #[error("Destination changed since the preview: {0:?}")]
    DestinationChanged(SyncPath),
    #[error("Destination did not store the content exactly, e.g. a resource fork: {0:?}")]
    ContentNotStored(SyncPath),
    #[error("Folder gained entries since the preview: {0:?}")]
    NotEmpty(SyncPath),
    #[error("No free name was found to put {0:?} back beside")]
    Occupied(SyncPath),
    #[error("The archive no longer holds {0:?}")]
    NotArchived(SyncPath),
    #[error("Operation does not apply to this entry kind: {0:?}")]
    Unsupported(SyncPath),
    #[error("Full durability cannot be guaranteed on this folder: {0:?}")]
    DurabilityUnsupported(SyncPath),
    #[error(transparent)]
    InvalidPath(#[from] InvalidSyncPath),
}

/// `version` as the entry `placed` shows it, stat taken after `observed_at`.
fn written(version: EntryVersion, placed: &LocalEntry, observed_at: SystemTime) -> Written {
    Written::observed(ObservedEntry::new(
        version,
        Fingerprint::new(&placed.metadata, observed_at),
    ))
}

impl LocalEndpoint {
    /// Make `path` hold the source's entry and return the version stored
    /// here. Anything replaced is archived for this run, or deleted where
    /// the run keeps no archive.
    pub fn copy_from(
        &self,
        source: &LocalEndpoint,
        path: &SyncPath,
        from: &ObservedEntry,
        current: Expected<'_>,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ApplyError> {
        self.copy_written(source, path, from, current, run, control)
            .map(|written| written.version)
    }

    /// `copy_from`, with the entry as a stat after placement shows it
    /// (ADR 0056): the rename can change the stat key's change time, and
    /// the key holds the file identity, so the staged file's stat cannot
    /// prove the placed one.
    pub fn copy_written(
        &self,
        source: &LocalEndpoint,
        path: &SyncPath,
        from: &ObservedEntry,
        current: Expected<'_>,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Written, ApplyError> {
        self.guarded_subtree(path)?;
        let policy = run.options.metadata();
        let source_entry = source
            .verified(path, from, run, control)
            .map_err(|error| changed_as(error, ApplyError::SourceChanged(path.clone())))?;
        let destination = match current {
            Expected::Absent => {
                if self.entry_at(path)?.is_some() {
                    return Err(ApplyError::DestinationChanged(path.clone()));
                }
                None
            }
            Expected::Present(current) => Some(
                self.verified(path, current, run, control)
                    .map_err(|error| {
                        changed_as(error, ApplyError::DestinationChanged(path.clone()))
                    })?,
            ),
        };

        let (staged, version) = match from.version().kind() {
            EntryKind::Directory => {
                if destination.is_some() {
                    return Err(ApplyError::Unsupported(path.clone()));
                }
                self.root
                    .create_directory(path, &source.root, source_entry.metadata(), &run.options)
                    .map_err(|error| write_error(path, error))?;
                let observed_at = SystemTime::now();
                let created = self
                    .entry_at(path)?
                    .ok_or_else(|| ApplyError::DestinationChanged(path.clone()))?;
                let version = self.entry_version(&created, policy, control)?;
                return Ok(written(version, &created, observed_at));
            }
            EntryKind::File => {
                // PLAN.md §4.9: the pair's bandwidth limit paces the data
                // as it is read; `total` counts what was read so far.
                let mut paced = 0;
                let mut checkpoint = |total: u64| {
                    if let Some(pace) = run.pace()
                        && pace.wait(total.saturating_sub(paced), control) == ScanControl::Cancel
                    {
                        return ScanControl::Cancel;
                    }
                    paced = paced.max(total);
                    control()
                };
                let staged = self
                    .root
                    .stage_file(
                        path,
                        &source.root,
                        source_entry.metadata(),
                        &run.options,
                        &mut checkpoint,
                    )
                    .map_err(|error| match error {
                        WriteError::Source(foldover_fs::HashError::Cancelled) => {
                            ApplyError::Scan(ScanError::Cancelled)
                        }
                        WriteError::Source(_) => ApplyError::SourceChanged(path.clone()),
                        error => write_error(path, error),
                    })?;
                let metadata = staged
                    .metadata()
                    .map_err(|error| write_error(path, error.into()))?;
                let extended = staged
                    .extended_metadata(&mut checkpoint)
                    .map_err(|source| super::metadata_error(Some(path.clone()), source))?;
                let version = entry_version(
                    Payload::File(staged.data_digest()),
                    &observed(&metadata, Some(&extended)),
                    policy,
                );
                (staged.into_staged(), Some((version, metadata)))
            }
            EntryKind::Symlink => {
                let target = source_entry
                    .link_target()
                    .ok_or_else(|| ApplyError::Unsupported(path.clone()))?;
                let staged = self
                    .root
                    .stage_symlink(path, target)
                    .map_err(|error| write_error(path, error))?;
                (staged, None)
            }
        };
        if let Some((version, _)) = &version
            && version.content() != from.version().content()
        {
            return Err(ApplyError::ContentNotStored(path.clone()));
        }

        // The cheap stat recheck narrows the window since verification.
        let placement = match &destination {
            None => Placement::Create,
            Some(destination) => {
                if self.entry_at(path)?.map(|entry| entry.metadata)
                    != Some(destination.metadata.clone())
                {
                    return Err(ApplyError::DestinationChanged(path.clone()));
                }
                Placement::Replace
            }
        };
        let durability = run.options.durability();
        let displaced = self
            .root
            .place(staged, path, placement, durability)
            .map_err(|error| match error {
                WriteError::Exists | WriteError::Changed => {
                    ApplyError::DestinationChanged(path.clone())
                }
                error => write_error(path, error),
            })?;
        if let Some(displaced) = displaced {
            self.set_aside(displaced, path, run)?;
        }

        #[cfg(test)]
        tests::after_write();
        match version {
            Some((version, staged)) => {
                Ok(self.confirm_written(path, version, &staged, policy, control))
            }
            // Links carry no copied metadata; record what was placed.
            None => {
                let observed_at = SystemTime::now();
                let placed = self
                    .entry_at(path)?
                    .ok_or_else(|| ApplyError::DestinationChanged(path.clone()))?;
                let version = self.entry_version(&placed, policy, control)?;
                Ok(written(version, &placed, observed_at))
            }
        }
    }

    /// Give `path` the source's synced metadata, leaving content alone, and
    /// return the version stored here.
    pub fn update_metadata_from(
        &self,
        source: &LocalEndpoint,
        path: &SyncPath,
        from: &ObservedEntry,
        current: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<EntryVersion, ApplyError> {
        self.update_metadata_written(source, path, from, current, run, control)
            .map(|written| written.version)
    }

    /// `update_metadata_from`, with the entry as the stat after the update
    /// shows it (ADR 0056).
    pub fn update_metadata_written(
        &self,
        source: &LocalEndpoint,
        path: &SyncPath,
        from: &ObservedEntry,
        current: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Written, ApplyError> {
        self.guarded(path)?;
        if from.version().content() != current.version().content() {
            return Err(ApplyError::Unsupported(path.clone()));
        }
        let source_entry = source
            .verified(path, from, run, control)
            .map_err(|error| changed_as(error, ApplyError::SourceChanged(path.clone())))?;
        let destination = self
            .verified(path, current, run, control)
            .map_err(|error| changed_as(error, ApplyError::DestinationChanged(path.clone())))?;
        if destination.metadata.kind() == NodeKind::Symlink {
            // Link metadata is not copied; the content already matches.
            return Ok(Written::unobserved(current.version()));
        }
        let policy = run.options.metadata();
        let updated = self
            .root
            .update_metadata_observed(
                path,
                destination.metadata(),
                &source.root,
                source_entry.metadata(),
                &run.options,
            )
            .map_err(|error| match error {
                WriteError::Changed => ApplyError::DestinationChanged(path.clone()),
                error => write_error(path, error),
            })?;
        #[cfg(test)]
        tests::after_write();
        let capture = super::capture_for(policy, destination.metadata.kind());
        let mut snapshot = |entry: foldover_fs::UpdatedEntry| {
            let (stat, extended) = entry
                .snapshot(capture, &mut |_| control())
                .map_err(|error| super::metadata_error(Some(path.clone()), error))?;
            let version = metadata_version(
                current.version().content(),
                &observed(&stat, Some(&extended)),
                policy,
            );
            Ok::<_, ApplyError>((stat, version))
        };
        let Ok((metadata, stored)) = snapshot(updated) else {
            return Ok(Written::unverified_metadata(from.version()));
        };
        // The driver strips special bits on chmod and derives executable
        // bits from the destination when permissions are ignored. In those
        // cases even a match with the raw source is not independent proof.
        let special_modes =
            (source_entry.metadata.permissions() | destination.metadata.permissions()) & 0o7000
                != 0;
        let executable_only = policy.permissions() == foldover_types::Propagation::Ignore
            && source_entry.metadata.kind() == NodeKind::File
            && source_entry.metadata.permissions() & 0o111 != 0;
        if stored != from.version() || special_modes || executable_only {
            // Measure the representation independently, including mtime rounding.
            let Ok(reference) = self.root.project_metadata(
                path,
                destination.metadata(),
                &source.root,
                source_entry.metadata(),
                &run.options,
            ) else {
                return Ok(Written::unverified_metadata(from.version()));
            };
            let Ok((_, intended)) = snapshot(reference) else {
                return Ok(Written::unverified_metadata(from.version()));
            };
            if stored != intended {
                return Ok(Written::unobserved(intended));
            }
        }
        Ok(self.confirm_written(path, stored, &metadata, policy, control))
    }

    /// A rename can change ctime, and an independent edit can preserve the
    /// inode, size and mtime. Only a confirming read can bind the live stat
    /// to the version of the completed write. This observation is optional.
    fn confirm_written(
        &self,
        path: &SyncPath,
        version: EntryVersion,
        expected: &EntryMetadata,
        policy: MetadataPolicy,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Written {
        let observed_at = SystemTime::now();
        if let Ok(Some(placed)) = self.entry_at(path)
            && placed.metadata.identity() == expected.identity()
            && placed.metadata.kind() == expected.kind()
            && placed.metadata.size() == expected.size()
            && placed.metadata.modified() == expected.modified()
            && self.entry_version(&placed, policy, control).ok() == Some(version)
        {
            return written(version, &placed, observed_at);
        }
        Written::unobserved(version)
    }

    /// Move the file or link at `from`, still `current`, to `to`, creating
    /// missing folders. Its content is untouched, so nothing is archived;
    /// nothing at `to` is replaced.
    pub fn move_entry(
        &self,
        from: &SyncPath,
        current: &ObservedEntry,
        to: &SyncPath,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(), ApplyError> {
        self.guarded_subtree(from)?;
        self.guarded_subtree(to)?;
        let entry = self
            .verified(from, current, run, control)
            .map_err(|error| changed_as(error, ApplyError::DestinationChanged(from.clone())))?;
        self.root
            .move_entry(from, entry.metadata(), to, run.options.durability())
            .map_err(|error| match error {
                WriteError::Exists => ApplyError::DestinationChanged(to.clone()),
                WriteError::Changed => ApplyError::DestinationChanged(from.clone()),
                WriteError::UnsupportedEntry => ApplyError::Unsupported(from.clone()),
                error => write_error(from, error),
            })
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
        self.guarded_subtree(path)?;
        let entry = self
            .verified(path, current, run, control)
            .map_err(|error| changed_as(error, ApplyError::DestinationChanged(path.clone())))?;
        let durability = run.options.durability();
        let result = match current.version().content() {
            EntryContent::Directory => {
                self.root
                    .remove_directory(path, entry.metadata(), durability)
            }
            _ => match run.archiving() {
                Archiving::Kept => {
                    self.root
                        .archive(path, entry.metadata(), &run.archive_path(path)?, durability)
                }
                Archiving::Off => self.root.delete(path, entry.metadata(), durability),
            },
        };
        result.map_err(|error| match error {
            WriteError::NotEmpty => ApplyError::NotEmpty(path.clone()),
            WriteError::Changed => ApplyError::DestinationChanged(path.clone()),
            error => write_error(path, error),
        })
    }

    /// Archive a temporary an interrupted write left behind. It may hold a
    /// displaced original, so it is deleted only where the run keeps no
    /// archive, as the person chose for that folder, even one an earlier,
    /// archiving run left.
    pub fn recover_leftover(&self, leftover: &SyncPath, run: &RunScope) -> Result<(), ApplyError> {
        self.guarded(leftover)?;
        let metadata = self
            .root
            .metadata(leftover)
            .map_err(|source| ScanError::Io {
                path: Some(leftover.clone()),
                source,
            })?;
        let durability = run.options.durability();
        match run.archiving() {
            Archiving::Kept => self.root.archive(
                leftover,
                &metadata,
                &run.archive_path(leftover)?,
                durability,
            ),
            Archiving::Off => self.root.delete(leftover, &metadata, durability),
        }
        .map_err(|error| write_error(leftover, error))
    }

    /// Archive what a placement displaced from `path`, or delete it where
    /// the run keeps no archive.
    pub(crate) fn set_aside(
        &self,
        displaced: Displaced,
        path: &SyncPath,
        run: &RunScope,
    ) -> Result<(), ApplyError> {
        let durability = run.options.durability();
        match run.archiving() {
            Archiving::Kept => {
                self.root
                    .archive_displaced(displaced, &run.archive_path(path)?, durability)
            }
            Archiving::Off => self.root.discard_displaced(displaced, durability),
        }
        .map_err(|error| write_error(path, error))
    }

    /// Re-observe `path` and prove it still holds the planned entry. An
    /// unchanged fingerprint proves it without rereading data.
    pub(crate) fn verified(
        &self,
        path: &SyncPath,
        expected: &ObservedEntry,
        run: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<LocalEntry, ApplyError> {
        let changed = || ApplyError::DestinationChanged(path.clone());
        let entry = self.entry_at(path)?.ok_or_else(changed)?;
        if expected.fingerprint().proves_unchanged(&entry.metadata) {
            return Ok(entry);
        }
        if self.entry_version(&entry, run.options.metadata(), control)? != expected.version() {
            return Err(changed());
        }
        Ok(entry)
    }
}

fn changed_as(error: ApplyError, changed: ApplyError) -> ApplyError {
    match error {
        ApplyError::DestinationChanged(_) | ApplyError::Scan(ScanError::Changed(_)) => changed,
        error => error,
    }
}

fn write_error(path: &SyncPath, source: WriteError) -> ApplyError {
    ApplyError::Write {
        path: path.clone(),
        source,
    }
}

#[cfg(test)]
mod tests;
