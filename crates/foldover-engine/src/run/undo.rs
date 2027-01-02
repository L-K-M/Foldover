//! Undo the newest writing run (ADR 0029, PLAN.md §3.8), or an interrupted
//! run and the runs that continued it, newest first (ADR 0055). What it created
//! goes to a new archive run; what it replaced or archived comes back from
//! its archive. Each entry is undone only while its path still holds what
//! the run left there; anything else is listed, never forced. Undone paths
//! get their base from before the run back, so the next preview shows what
//! syncing again would redo.
//!
//! ```text
//! journal (write order)          undo (reverse order)
//! 0 create  photos/              4 put back  old/notes.txt
//! 1 create  photos/a.jpg         3 put back  report.txt, after archiving
//! 2 meta    readme.md              what replaced it
//! 3 replace report.txt           2 listed: earlier metadata is not kept
//! 4 archive old/notes.txt        1 archive   photos/a.jpg
//!                                0 remove    photos/ (empty again)
//! ```

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use foldover_endpoint::ApplyError;
use foldover_state::Journal;
use foldover_types::EntryKind;

use super::*;

/// What undoing a run did.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct UndoReport {
    completion: Completion,
    archive: String,
    removed: u64,
    archived_in: SideCounts,
    restored: u64,
    beside: u64,
    not_undone: Vec<Failure>,
}

impl UndoReport {
    pub fn completion(&self) -> Completion {
        self.completion
    }

    /// The undo's own folder under `.foldover/archive`, holding what the
    /// undone run had created.
    pub fn archive(&self) -> &str {
        &self.archive
    }

    /// Entries the run created, now archived.
    pub fn removed(&self) -> u64 {
        self.removed
    }

    /// Entries the undo left in each folder's archive: what the undone run
    /// created there, and what it replaced to put back an earlier version.
    pub fn archived_in(&self) -> SideCounts {
        self.archived_in
    }

    /// Entries the run replaced or archived, back at their paths.
    pub fn restored(&self) -> u64 {
        self.restored
    }

    /// Archived entries put back beside a newer entry at their path.
    pub fn beside(&self) -> u64 {
        self.beside
    }

    /// Entries left as they are, and why.
    pub fn not_undone(&self) -> &[Failure] {
        &self.not_undone
    }
}

const CHANGED: &str = "Changed since the sync; left as it is";
const METADATA_ONLY: &str = "Only its metadata changed, and the earlier metadata is not kept";
const NOT_ARCHIVED: &str = "The earlier version is no longer in the archive";
const EMPTY_FOLDER: &str = "Empty folders are not recreated";
const OCCUPIED: &str = "Something new holds the path it moved from; left as it is";
const UNREADABLE: &str = "This path or a related folder could not be read; left unchanged";

impl PairRun {
    /// Undo `journal`, the pair's newest writing run or chain of runs. The
    /// roots must still be the folders those runs wrote.
    pub fn undo(
        self,
        journal: Journal,
        started: SystemTime,
        commit: &mut impl FnMut(u64, Commit<'_>) -> Result<(), crate::Error>,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<UndoReport, RunError> {
        let options = &self.options;
        for side in [Side::Left, Side::Right] {
            if options.durability() == Durability::Full
                && matches!(self.endpoints.endpoint(side), Endpoint::Sftp(_))
            {
                return Err(RunError::UnsupportedDurability { side });
            }
        }
        // Put back needs the archive a folder without records lacks.
        if let Some(side) = self.pair.draft().unrecorded() {
            return Err(RunError::UndoUnavailable { side });
        }
        let names = self
            .endpoints
            .endpoint(Side::Left)
            .name_matching()
            .either(self.endpoints.endpoint(Side::Right).name_matching());
        check_legacy_order(&journal, names)?;
        let identities = self.wrote(&journal)?;

        let revision = self.pair.revision();
        let scope = RunScope::new(started, self.pair.id(), options.clone());
        let name = scope.name().to_owned();
        // An undo writes too, on either side its run wrote, even a source
        // a person copied a change back into: only while it holds both
        // folders' leases.
        let leases = self.take_leases(identities, &name, Leased::Recorded, control, &NoProgress)?;
        let mut control = || leases.check(control);
        let control = &mut control;
        let mut report = UndoReport {
            archive: name.clone(),
            ..UndoReport::default()
        };
        let chained = journal.runs.len() > 1;
        let mut after = HashMap::new();
        let mut blocked = RelatedPaths::default();
        let mut archived = HashSet::new();
        let mut extra_archives = BTreeMap::new();
        let mut refilled = Vec::new();
        // Each run's inverses must be durable before planning against their
        // results, including folders implicitly put back by a restored child.
        'runs: for (index, journal_run) in journal.runs.iter().enumerate().rev() {
            let run = journal_run.run.as_str();
            let mut parents = HashSet::new();
            let mut folders = Vec::new();
            for batch in journal_run.entries.rchunks(COMMIT_BATCH) {
                if control() == ScanControl::Cancel {
                    report.completion = Completion::Cancelled;
                    break 'runs;
                }
                self.check_roots(identities)?;
                let mut steps = Vec::new();
                for entry in batch.iter().rev() {
                    let paths = || entry_paths(entry).map(|p| canonical(p, names));
                    let planned = if paths().any(|p| blocked.overlaps(&p)) {
                        Err(CHANGED.to_owned())
                    } else {
                        self.plan_undo(entry, &after, names, &scope, control)
                    };
                    let (step, current) = match planned {
                        Ok(step) => step,
                        Err(message) => {
                            if chained {
                                for path in paths() {
                                    blocked.insert(path);
                                }
                            }
                            report.not_undone.push(Failure {
                                path: Some(entry.path.clone()),
                                message,
                            });
                            continue;
                        }
                    };
                    // A folder the run removed comes back with the first entry
                    // put back inside it; decide once every child is handled.
                    if matches!(entry.action, JournalAction::Archive(version) if version.kind() == EntryKind::Directory)
                    {
                        folders.push(entry);
                        continue;
                    }
                    steps.push((entry, step, current));
                }
                if steps.is_empty() {
                    continue;
                }
                let restores: Vec<BaseUpdate> = steps
                    .iter()
                    .filter(|(_, step, _)| *step != Step::PutBackBeside)
                    .flat_map(|(entry, _, _)| restore(entry))
                    .collect();
                let forgotten: Vec<(Side, SyncPath)> = steps
                    .iter()
                    .flat_map(|(entry, _, _)| {
                        std::iter::once(&entry.path)
                            .chain(entry.moved_from.as_ref())
                            .map(|path| (entry.side, path.clone()))
                    })
                    .collect();
                let undoing = Commit::Undoing {
                    updates: &restores,
                    forgotten: &forgotten,
                };
                commit(revision, undoing).map_err(RunError::Commit)?;
                let mut undid = Vec::new();
                let mut protected = None;
                for (entry, step, current) in steps {
                    let key = (entry.side, canonical(&entry.path, names));
                    // A second displacement of the same path cannot overwrite
                    // the newest version in this Undo's archive: it goes to one
                    // of its own, which the report's archive does not list.
                    let (destination, own_archive) = if chained
                        && matches!(step, Step::Remove | Step::Replace)
                        && !archived.insert(key.clone())
                    {
                        let archive = extra_archives.entry(run).or_insert_with(|| {
                            RunScope::new(started, self.pair.id(), options.clone())
                        });
                        (archive as &RunScope, false)
                    } else {
                        (&scope, true)
                    };
                    // Whether a step that succeeds leaves an entry there.
                    let archives = matches!(step, Step::Remove | Step::Replace) && own_archive;
                    match self.undo_entry(
                        entry,
                        current.as_deref(),
                        step,
                        run,
                        destination,
                        control,
                    ) {
                        Ok(Placed::AtPath) if step == Step::Remove => {
                            if chained {
                                after.insert(key, Presence::Absent);
                            }
                            report.removed += 1;
                            if archives {
                                report.archived_in.add(entry.side, 1);
                            }
                        }
                        Ok(Placed::AtPath) => {
                            if chained {
                                if let Some(from) = &entry.moved_from {
                                    after.insert(key, Presence::Absent);
                                    after.insert(
                                        (entry.side, canonical(from, names)),
                                        Presence::Restored,
                                    );
                                } else {
                                    after.insert(key, Presence::Restored);
                                }
                            }
                            report.restored += 1;
                            if archives {
                                report.archived_in.add(entry.side, 1);
                            }
                            let restored = entry.moved_from.as_ref().unwrap_or(&entry.path);
                            let mut parent = canonical(restored, names).parent();
                            while let Some(path) = parent {
                                parent = path.parent();
                                if !parents.insert((entry.side, path)) {
                                    break;
                                }
                            }
                        }
                        Ok(Placed::Beside) => {
                            if index > 0 {
                                protected
                                    .get_or_insert_with(RelatedPaths::default)
                                    .insert(key.1.clone());
                                blocked.insert(key.1);
                            }
                            report.beside += 1;
                            if archives {
                                report.archived_in.add(entry.side, 1);
                            }
                        }
                        Err(message) => {
                            if chained {
                                for p in entry_paths(entry) {
                                    blocked.insert(canonical(p, names));
                                }
                            }
                            report.not_undone.push(Failure {
                                path: Some(entry.path.clone()),
                                message,
                            });
                            continue;
                        }
                    }
                    undid.push(entry.seq);
                }
                if let Some(protected) = protected {
                    // Once this restored-beside row is spent, a retry has no
                    // other evidence that the active file belongs to a person.
                    retire_protected(&journal.runs[..index], protected, names, |run, seqs| {
                        commit(revision, Commit::Undid { run, seqs }).map_err(RunError::Commit)
                    })?;
                }
                // Undoing again after a cancel or crash skips these; without
                // this, a retry finds them back and lists each as changed or
                // no longer archived.
                if !undid.is_empty() {
                    commit(revision, Commit::Undid { run, seqs: &undid })
                        .map_err(RunError::Commit)?;
                }
            }

            for batch in folders.chunks(COMMIT_BATCH) {
                if control() == ScanControl::Cancel {
                    report.completion = Completion::Cancelled;
                    break 'runs;
                }
                self.check_roots(identities)?;
                let mut seqs = Vec::new();
                for folder in batch {
                    let key = (folder.side, canonical(&folder.path, names));
                    let exists = match after.get(&key) {
                        Some(Presence::Directory) => true,
                        Some(_) => false,
                        None => self
                            .observation(folder.side)
                            .entries()
                            .get(&folder.path)
                            .is_some_and(|current| {
                                current.version().kind() == EntryKind::Directory
                            }),
                    };
                    if exists || parents.contains(&key) {
                        report.restored += 1;
                        refilled.extend(restore(folder));
                        seqs.push(folder.seq);
                        if chained {
                            after.insert(key, Presence::Directory);
                        }
                    } else {
                        report.not_undone.push(Failure {
                            path: Some(folder.path.clone()),
                            message: EMPTY_FOLDER.into(),
                        });
                    }
                }
                // The oldest run can use the final commit. For every newer
                // run, an older write to the folder must see this baseline
                // and may then supersede it.
                if index > 0 && !seqs.is_empty() {
                    commit(
                        revision,
                        Commit::Undoing {
                            updates: &refilled,
                            forgotten: &[],
                        },
                    )
                    .map_err(RunError::Commit)?;
                    commit(revision, Commit::Undid { run, seqs: &seqs })
                        .map_err(RunError::Commit)?;
                    refilled.clear();
                }
            }
        }
        if let Some(error) = leases.failure() {
            return Err(error.into());
        }
        if control() == ScanControl::Cancel {
            report.completion = Completion::Cancelled;
        }

        // A finished undo spends the journal; a cancelled one keeps it, so
        // undoing again picks up what is left.
        if report.completion == Completion::Finished {
            let last = Commit::Undone { updates: &refilled };
            commit(revision, last).map_err(RunError::Commit)?;
        }
        Ok(report)
    }

    /// The identities of the folders `journal`'s runs wrote, once both
    /// roots hold them. Each run keeps its own with its entries: a first
    /// sync records the pair's only when it finishes, and one that stopped
    /// may be undone too. A run an older agent journaled kept none; the
    /// pair's stand in, as they always did.
    fn wrote(&self, journal: &Journal) -> Result<[EndpointId; 2], RunError> {
        let recorded = match (
            self.identities.side(Side::Left),
            self.identities.side(Side::Right),
        ) {
            (Some(left), Some(right)) => Some([left, right]),
            _ => None,
        };
        let mut sets = journal
            .runs
            .iter()
            .map(|run| run.identities.or(recorded).ok_or(RunError::UndoUnconfirmed));
        let roots = sets.next().ok_or(RunError::NothingToUndo)??;
        for result in sets {
            let set = result?;
            for (index, side) in [Side::Left, Side::Right].into_iter().enumerate() {
                if roots[index] != set[index] {
                    return Err(RunError::IdentityChanged { side });
                }
            }
        }
        self.check_roots(roots)?;
        Ok(roots)
    }

    /// What undoing `entry` needs, judged from the fresh observation, or
    /// why it stays as it is.
    fn plan_undo<'a>(
        &'a self,
        entry: &JournalEntry,
        after: &HashMap<(Side, SyncPath), Presence>,
        names: NameMatching,
        scope: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<(Step, Option<Cow<'a, ObservedEntry>>), String> {
        // Missing rows from a failed scan cannot authorize a restore or rename.
        for path in std::iter::once(&entry.path).chain(entry.moved_from.as_ref()) {
            let canonical =
                SyncPath::try_from(crate::plan::name_key(path.as_bytes(), names).as_ref())
                    .expect("a name key is a valid path");
            for observation in [&self.left, &self.right] {
                if observation.entries().contains_key(path) {
                    continue;
                }
                // Archived and moved-away journal names may no longer be in
                // either observation or the base used to build `uncertain`.
                // A changed listing still cannot prove these names absent.
                if observation.unstable_directories().iter().any(|directory| {
                    directory.as_ref().is_none_or(|directory| {
                        let directory = SyncPath::try_from(
                            crate::plan::name_key(directory.as_bytes(), names).as_ref(),
                        )
                        .expect("a name key is a valid path");
                        directory == canonical || directory.is_ancestor_of(&canonical)
                    })
                }) {
                    return Err(UNREADABLE.into());
                }
            }
            for unread in self
                .left
                .unavailable()
                .iter()
                .chain(self.right.unavailable())
                .chain(&self.uncertain)
            {
                let unread =
                    SyncPath::try_from(crate::plan::name_key(unread.as_bytes(), names).as_ref())
                        .expect("a name key is a valid path");
                if canonical == unread
                    || canonical.is_ancestor_of(&unread)
                    || unread.is_ancestor_of(&canonical)
                {
                    return Err(UNREADABLE.into());
                }
            }
        }
        let prior = |p: &SyncPath| after.get(&(entry.side, canonical(p, names))).copied();
        let present = |p: &SyncPath| match prior(p) {
            Some(Presence::Absent) => false,
            Some(Presence::Restored | Presence::Directory) => true,
            None => self.observation(entry.side).entries().contains_key(p),
        };
        let (version, step) = match entry.action {
            JournalAction::Metadata(_) => return Err(METADATA_ONLY.into()),
            JournalAction::Archive(_) => {
                return Ok((
                    if present(&entry.path) {
                        Step::PutBackBeside
                    } else {
                        Step::PutBack
                    },
                    None,
                ));
            }
            JournalAction::Create(v) => (v, Step::Remove),
            JournalAction::Replace(v) => (v, Step::Replace),
            JournalAction::Move(v) => {
                if present(entry.moved_from.as_ref().ok_or(CHANGED)?) {
                    return Err(OCCUPIED.into());
                }
                (v, Step::MoveBack)
            }
        };
        let current = match prior(&entry.path) {
            Some(Presence::Absent) => return Err(CHANGED.into()),
            Some(Presence::Restored | Presence::Directory) => Cow::Owned(
                self.endpoints
                    .endpoint(entry.side)
                    .confirm_journal_version(&entry.path, version, scope, control)
                    .map_err(|err| err.to_string())?,
            ),
            None => Cow::Borrowed(
                self.observation(entry.side)
                    .entries()
                    .get(&entry.path)
                    .filter(|observed| observed.version() == version)
                    .ok_or(CHANGED)?,
            ),
        };
        Ok((step, Some(current)))
    }

    fn undo_entry(
        &self,
        entry: &JournalEntry,
        current: Option<&ObservedEntry>,
        step: Step,
        run: &str,
        scope: &RunScope,
        control: &mut impl FnMut() -> ScanControl,
    ) -> Result<Placed, String> {
        let endpoint = self.endpoints.endpoint(entry.side);
        let durability = self.pair.draft().options().durability();
        let message = |error: ApplyError| match error {
            ApplyError::NotArchived(_) => NOT_ARCHIVED.to_owned(),
            error => error.to_string(),
        };
        let put_back = |run: &str| {
            endpoint
                .put_back(run, &entry.path, durability)
                .map(|placed| {
                    if placed == entry.path {
                        Placed::AtPath
                    } else {
                        Placed::Beside
                    }
                })
                .map_err(message)
        };
        match (step, current) {
            (Step::Remove, Some(current)) => endpoint
                .remove(&entry.path, current, scope, control)
                .map(|()| Placed::AtPath)
                .map_err(message),
            (Step::Replace, Some(current)) => {
                endpoint
                    .remove(&entry.path, current, scope, control)
                    .map_err(message)?;
                put_back(run).inspect_err(|_| {
                    // Nothing to bring back: return what the run left.
                    let _ = endpoint.put_back(scope.name(), &entry.path, durability);
                })
            }
            (Step::PutBack | Step::PutBackBeside, _) => put_back(run),
            (Step::MoveBack, Some(current)) => {
                let from = entry.moved_from.as_ref().ok_or(CHANGED)?;
                endpoint
                    .move_entry(&entry.path, current, from, scope, control)
                    .map(|()| Placed::AtPath)
                    .map_err(message)
            }
            (Step::Remove | Step::Replace | Step::MoveBack, None) => Err(CHANGED.to_owned()),
        }
    }
}

#[derive(Clone, Copy)]
enum Presence {
    Absent,
    Restored,
    Directory,
}

fn entry_paths(entry: &JournalEntry) -> impl Iterator<Item = &SyncPath> {
    std::iter::once(&entry.path).chain(entry.moved_from.as_ref())
}

fn canonical(path: &SyncPath, names: NameMatching) -> SyncPath {
    match crate::plan::name_key(path.as_bytes(), names) {
        std::borrow::Cow::Borrowed(_) => path.clone(),
        std::borrow::Cow::Owned(key) => {
            SyncPath::try_from(key).expect("a name key is a valid path")
        }
    }
}

#[derive(Default)]
struct RelatedPaths {
    paths: PathPrefixIndex,
    parents: BTreeSet<SyncPath>,
}

impl RelatedPaths {
    fn insert(&mut self, path: SyncPath) {
        self.paths.insert(&path);
        let mut parent = path.parent();
        while let Some(p) = parent {
            parent = p.parent();
            if !self.parents.insert(p) {
                break;
            }
        }
    }
    fn overlaps(&self, path: &SyncPath) -> bool {
        self.paths.contains(path) || self.parents.contains(path)
    }
}

/// An older entry that touches a protected path cannot be undone safely.
/// A move also protects its other name for all still earlier entries.
fn retire_protected(
    older: &[foldover_state::RunJournal],
    mut protected: RelatedPaths,
    names: NameMatching,
    mut retire: impl FnMut(&str, &[u64]) -> Result<(), RunError>,
) -> Result<(), RunError> {
    let mut runs = Vec::new();
    for run in older.iter().rev() {
        let mut seqs = Vec::new();
        for entry in run.entries.iter().rev() {
            let paths = || entry_paths(entry).map(|path| canonical(path, names));
            if paths().any(|path| protected.overlaps(&path)) {
                for path in paths() {
                    protected.insert(path);
                }
                seqs.push(entry.seq);
            }
        }
        if !seqs.is_empty() {
            runs.push((run.run.as_str(), seqs));
        }
    }
    // Spend from oldest to newest, so a crash cannot remove a move's
    // connection between the two names before it protected the earlier one.
    for (run, seqs) in runs.into_iter().rev() {
        for batch in seqs.rchunks(COMMIT_BATCH) {
            retire(run, batch)?;
        }
    }
    Ok(())
}

/// Pre-v36 SQLite chains survive migration, but independent runs could have
/// started out of clock order. Disjoint writes commute. Related paths share
/// content or baseline state, so guessing could restore the wrong version.
fn check_legacy_order(journal: &Journal, names: NameMatching) -> Result<(), RunError> {
    let mut legacy = journal.runs.iter().filter(|r| r.legacy_order);
    if legacy.clone().nth(1).is_none() {
        return Ok(());
    }
    let mut older = RelatedPaths::default();
    for run in &mut legacy {
        let paths = || {
            run.entries
                .iter()
                .flat_map(entry_paths)
                .map(|p| canonical(p, names))
        };
        if paths().any(|p| older.overlaps(&p)) {
            return Err(RunError::UndoOrderUnknown);
        }
        for p in paths() {
            older.insert(p);
        }
    }
    Ok(())
}

/// How one journal entry is undone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    /// Archive what the run created.
    Remove,
    /// Archive what the run left and put back what it replaced.
    Replace,
    /// Put back what the run archived, at its path.
    PutBack,
    /// Something holds the path now: put back beside it; the base stays.
    PutBackBeside,
    /// Rename what the run moved back to where it was.
    MoveBack,
}

/// Where an undone entry ended up.
enum Placed {
    AtPath,
    /// Beside a newer entry, as `name (restored).ext`.
    Beside,
}

/// The base an undone path had before the run; a move's new path had
/// none, and its old one gets back what it had.
fn restore(entry: &JournalEntry) -> Vec<BaseUpdate> {
    let path = entry.moved_from.as_ref().unwrap_or(&entry.path);
    let mut updates = Vec::new();
    if entry.moved_from.is_some() {
        updates.push(BaseUpdate::Forget(entry.path.clone()));
    }
    updates.push(match before(entry) {
        Some(base) => BaseUpdate::Record(path.clone(), base),
        None => BaseUpdate::Forget(path.clone()),
    });
    updates
}

/// What the undone path's base was before the run, as far as the folder
/// still holds it. A move goes back as the run left it: metadata it
/// brought stays, as undo leaves metadata-only changes, so its side
/// records that version. Same content on both sides keeps the pair.
fn before(entry: &JournalEntry) -> Option<BaselineEntry> {
    let base = entry.before?;
    let JournalAction::Move(moved) = entry.action else {
        return Some(base);
    };
    let (left, right) = match entry.side {
        Side::Left => (moved, base.right()),
        Side::Right => (base.left(), moved),
    };
    Some(BaselineEntry::new(left, right).unwrap_or(base))
}
