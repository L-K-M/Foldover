use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use foldover_types::{Digest, LocalRoot, PairDraft, PairId, SyncMode};

use super::*;

/// ADR 0054: a gentle run copies one at a time between this Mac's disks,
/// keeps its copies to a server, and syncs the same either way.
#[test]
fn a_gentle_run_narrows_only_local_copies_and_syncs_the_same() {
    for right_kind in [RightKind::Local, RightKind::Sftp] {
        if right_kind == RightKind::Sftp && sftp_server().is_none() {
            continue;
        }
        let mut pair = fixture(SyncMode::Sync);
        pair.right_kind = right_kind;
        for index in 0..20 {
            fs::write(
                pair.left.path().join(format!("file-{index}")),
                index.to_string(),
            )
            .unwrap();
        }
        let full = pair.prepare().workers();
        pair.effort = Effort::Gentle;
        let gentle = pair.prepare().workers();
        match right_kind {
            RightKind::Local => assert_eq!(gentle, NonZeroUsize::MIN),
            RightKind::Sftp => assert_eq!(gentle, full),
        }
        let report = pair.sync();
        assert_eq!(report.completion(), Completion::Finished);
        for index in 0..20 {
            assert_eq!(
                fs::read(pair.right.path().join(format!("file-{index}"))).unwrap(),
                index.to_string().as_bytes()
            );
        }
    }
}

#[test]
fn new_folders_with_sidecars_still_copy_readable_children() {
    for right_kind in [RightKind::Local, RightKind::Sftp] {
        if right_kind == RightKind::Sftp && sftp_server().is_none() {
            continue;
        }
        for mode in [
            SyncMode::Sync,
            SyncMode::Backup { source: Side::Left },
            SyncMode::Mirror { source: Side::Left },
        ] {
            let mut pair = fixture(mode);
            pair.right_kind = right_kind;
            fs::create_dir_all(pair.left.path().join("folder/nested")).unwrap();
            fs::write(
                pair.left.path().join("folder/nested/._LICENSE"),
                b"metadata",
            )
            .unwrap();
            fs::write(pair.left.path().join("folder/nested/kept"), b"content").unwrap();
            fs::write(pair.left.path().join("independent"), b"also copied").unwrap();
            let report = pair.sync();
            assert_eq!(report.completion(), Completion::Finished);
            assert_eq!(report.failures().len(), 1);
            assert_eq!(
                report.failures()[0].path(),
                Some(&path(b"folder/nested/._LICENSE"))
            );
            assert_eq!(
                fs::read(pair.right.path().join("folder/nested/kept")).unwrap(),
                b"content"
            );
            assert_eq!(
                fs::read(pair.right.path().join("independent")).unwrap(),
                b"also copied"
            );
            assert!(!pair.right.path().join("folder/nested/._LICENSE").exists());
        }
    }
}

/// Change a listing after traversal starts, without depending on readdir order.
struct ChurnOnList {
    root: std::path::PathBuf,
    side: Side,
    changed: std::cell::Cell<bool>,
}

impl RunProgress for ChurnOnList {
    fn observed(&self, side: Side, step: ObserveStep) {
        if side == self.side && step == ObserveStep::Listed && !self.changed.replace(true) {
            // Finder state is deliberately excluded from sync, but creating it
            // still changes the containing directory's membership.
            fs::write(self.root.join(".DS_Store"), b"churn").unwrap();
        }
    }
    fn planned(&self, _: u64, _: u64) {}
    fn applied(&self, _: u64) {}
    fn waiting(&self, _: Option<&str>) {}
}

#[test]
fn root_churn_syncs_safe_files_without_deleting_unproven_absences() {
    for mode in [
        SyncMode::Sync,
        SyncMode::Backup { source: Side::Left },
        SyncMode::Mirror { source: Side::Left },
    ] {
        let mut pair = fixture(mode);
        fs::write(pair.left.path().join("missing"), b"preserve").unwrap();
        fs::write(pair.left.path().join("unchanged"), b"same").unwrap();
        pair.sync();
        let previous = pair.base[&path(b"missing")];
        fs::remove_file(pair.left.path().join("missing")).unwrap();
        fs::write(pair.left.path().join("safe"), b"copy now").unwrap();
        let churn = ChurnOnList {
            root: pair.left.path().to_path_buf(),
            side: Side::Left,
            changed: std::cell::Cell::new(false),
        };
        let prepared = PairRun::prepare(pair.inputs(), &mut proceed, &churn).unwrap();
        assert!(churn.changed.get());
        let preview = prepared.preview();
        assert!(
            preview
                .failures()
                .iter()
                .any(|failure| failure.path().is_none())
        );
        let mut store = pair.store();
        let outcome = prepared
            .execute(
                Approval::default(),
                RunContext::Reviewed,
                STARTED,
                &mut |revision, commit| store.apply(revision, commit),
                &mut proceed,
                &NoProgress,
            )
            .unwrap();
        let RunOutcome::Ran(report) = outcome else {
            panic!("run needs approval")
        };
        assert_eq!(report.completion(), Completion::Finished);
        assert!(
            report
                .failures()
                .iter()
                .any(|failure| failure.path().is_none())
        );
        assert_eq!(
            fs::read(pair.right.path().join("safe")).unwrap(),
            b"copy now"
        );
        assert_eq!(
            fs::read(pair.right.path().join("missing")).unwrap(),
            b"preserve"
        );
        assert_eq!(pair.base[&path(b"missing")], previous);
        pair.sync();
        if matches!(mode, SyncMode::Backup { .. }) {
            assert!(pair.right.path().join("missing").exists());
        } else {
            assert!(!pair.right.path().join("missing").exists());
        }
    }
}

#[test]
fn target_root_churn_still_permits_guarded_creates() {
    for mode in [
        SyncMode::Sync,
        SyncMode::Backup { source: Side::Left },
        SyncMode::Mirror { source: Side::Left },
    ] {
        let mut pair = fixture(mode);
        fs::write(pair.left.path().join("safe"), b"copy now").unwrap();
        fs::write(pair.right.path().join("existing"), b"untouched").unwrap();
        let churn = ChurnOnList {
            root: pair.right.path().to_path_buf(),
            side: Side::Right,
            changed: std::cell::Cell::new(false),
        };
        let prepared = PairRun::prepare(pair.inputs(), &mut proceed, &churn).unwrap();
        let mut store = pair.store();
        let outcome = prepared
            .execute(
                Approval::default(),
                RunContext::Reviewed,
                STARTED,
                &mut |revision, commit| store.apply(revision, commit),
                &mut proceed,
                &NoProgress,
            )
            .unwrap();
        let RunOutcome::Ran(report) = outcome else {
            panic!("run needs approval")
        };
        assert!(churn.changed.get());
        assert_eq!(report.completion(), Completion::Finished);
        assert_eq!(
            fs::read(pair.right.path().join("safe")).unwrap(),
            b"copy now"
        );
    }
}

struct Fixture {
    left: tempfile::TempDir,
    right: tempfile::TempDir,
    mode: SyncMode,
    revision: u64,
    base: BTreeMap<SyncPath, BaselineEntry>,
    identities: RecordedIdentities,
    resolutions: BTreeMap<SyncPath, foldover_types::Resolution>,
    skips: BTreeMap<SyncPath, foldover_types::Skip>,
    filters: Vec<String>,
    size_limit: Option<u64>,
    age_limit: Option<u32>,
    canary: Option<SyncPath>,
    durability: foldover_types::Durability,
    records: foldover_types::FolderRecords,
    bandwidth_limit: Option<u64>,
    review_policy: ReviewPolicy,
    removal_protection: RemovalProtection,
    right_kind: RightKind,
    journal: Option<foldover_state::Journal>,
    continuation: crate::JournalContinuation,
    /// In-memory folders that replace both temporary directories.
    memory: Option<[foldover_sim::MemoryEndpoint; 2]>,
    leases: LeaseTiming,
    effort: Effort,
}

/// How the fixture reaches its right folder.
#[derive(Clone, Copy, PartialEq)]
enum RightKind {
    Local,
    /// Through OpenSSH's `sftp-server` on standard streams.
    Sftp,
}

fn sftp_server() -> Option<std::path::PathBuf> {
    std::env::var_os("FOLDOVER_SFTP_SERVER")
        .map(std::path::PathBuf::from)
        .into_iter()
        .chain(
            [
                "/usr/libexec/sftp-server",
                "/usr/lib/openssh/sftp-server",
                "/usr/lib/ssh/sftp-server",
            ]
            .map(std::path::PathBuf::from),
        )
        .find(|path| path.exists())
}

/// The identities of the folders a test's hand-made commits wrote.
const FOLDERS: [EndpointId; 2] = [
    EndpointId::from_bytes([1; 16]),
    EndpointId::from_bytes([2; 16]),
];

/// The pair the fixture's runs belong to.
fn fixture_pair() -> PairId {
    PairId::from_bytes([1; 16]).unwrap()
}

fn fixture(mode: SyncMode) -> Fixture {
    Fixture {
        left: tempfile::tempdir().unwrap(),
        right: tempfile::tempdir().unwrap(),
        mode,
        revision: 1,
        base: BTreeMap::new(),
        identities: RecordedIdentities::default(),
        resolutions: BTreeMap::new(),
        skips: BTreeMap::new(),
        filters: Vec::new(),
        size_limit: None,
        age_limit: None,
        canary: None,
        durability: foldover_types::Durability::Standard,
        records: foldover_types::FolderRecords::Both,
        bandwidth_limit: None,
        review_policy: ReviewPolicy::Automatic,
        removal_protection: RemovalProtection::Enabled,
        right_kind: RightKind::Local,
        journal: None,
        continuation: crate::JournalContinuation::Replace,
        memory: None,
        leases: TEST_LEASES,
        effort: Effort::Full,
    }
}

/// Applies commits like the state store, journal included.
struct Store<'a> {
    revision: u64,
    base: &'a mut BTreeMap<SyncPath, BaselineEntry>,
    identities: &'a mut RecordedIdentities,
    journal: &'a mut Option<foldover_state::Journal>,
    continuation: crate::JournalContinuation,
}

impl Store<'_> {
    fn apply(&mut self, planned: u64, commit: Commit<'_>) -> Result<(), crate::Error> {
        if planned != self.revision {
            return Err(crate::Error::StaleRevision);
        }
        let updates = match commit {
            Commit::Identities { left, right } => {
                *self.identities = RecordedIdentities::new(Some(left), Some(right));
                return Ok(());
            }
            Commit::Base {
                run,
                identities,
                updates,
                journal,
                ..
            } => {
                match self.journal {
                    _ if journal.is_empty() => {}
                    Some(current) if current.runs.iter().any(|recorded| recorded.run == run) => {
                        let recorded = current
                            .runs
                            .iter_mut()
                            .find(|recorded| recorded.run == run)
                            .expect("found above");
                        recorded.entries.extend_from_slice(journal)
                    }
                    _ => {
                        let chain = self
                            .journal
                            .get_or_insert_with(|| foldover_state::Journal { runs: Vec::new() });
                        if self.continuation == crate::JournalContinuation::Replace {
                            chain.runs.clear();
                        }
                        chain.runs.push(foldover_state::RunJournal {
                            run: run.to_owned(),
                            legacy_order: false,
                            entries: journal.to_vec(),
                            identities: Some(identities),
                        });
                    }
                }
                updates
            }
            Commit::Undoing { updates, .. } => updates,
            Commit::Undid { run, seqs } => {
                let recorded = self.journal.as_mut().and_then(|journal| {
                    journal.runs.iter_mut().find(|recorded| recorded.run == run)
                });
                if let Some(recorded) = recorded {
                    recorded.entries.retain(|entry| !seqs.contains(&entry.seq));
                }
                return Ok(());
            }
            Commit::Undone { updates } => {
                *self.journal = None;
                updates
            }
        };
        for update in updates {
            match update {
                BaseUpdate::Record(path, entry) => {
                    self.base.insert(path.clone(), *entry);
                }
                BaseUpdate::Forget(path) => {
                    self.base.remove(path);
                }
            }
        }
        Ok(())
    }
}

fn root(path: &Path) -> LocalRoot {
    LocalRoot::from_bytes(path.as_os_str().as_bytes().to_vec()).unwrap()
}

const STARTED: std::time::SystemTime = std::time::UNIX_EPOCH;

fn proceed() -> ScanControl {
    ScanControl::Continue
}

fn path(bytes: &[u8]) -> SyncPath {
    SyncPath::try_from(bytes).unwrap()
}

impl Fixture {
    fn prepare(&self) -> PairRun {
        self.try_prepare().unwrap()
    }

    fn inputs(&self) -> RunInputs {
        let filters = foldover_types::Filters::new(self.filters.clone())
            .and_then(|filters| filters.with_size_limit(self.size_limit))
            .and_then(|filters| filters.with_age_limit(self.age_limit))
            .unwrap();
        let draft = PairDraft::new(
            "pair".into(),
            root(self.left.path()),
            root(self.right.path()),
            self.mode,
        )
        .unwrap()
        .with_options(
            foldover_types::PairOptions::new(
                foldover_types::MetadataPolicy::default(),
                self.durability,
            )
            .with_filters(filters)
            .with_canary(self.canary.clone())
            .unwrap()
            .with_records(self.records)
            .with_bandwidth_limit(self.bandwidth_limit)
            .unwrap()
            .with_review_policy(self.review_policy)
            .with_removal_protection(self.removal_protection),
        );
        let pair = PairConfig::from_stored(fixture_pair(), self.revision, draft).unwrap();
        RunInputs::new(
            pair,
            self.base.clone(),
            self.identities,
            self.resolutions.clone(),
        )
        .with_skips(self.skips.clone())
        .with_lease_timing(self.leases)
        .with_effort(self.effort)
    }

    fn try_prepare(&self) -> Result<PairRun, RunError> {
        let inputs = self.inputs();
        if let Some([left, right]) = &self.memory {
            let endpoints = foldover_endpoint::EndpointPair::new(
                foldover_endpoint::Endpoint::Memory(left.clone()),
                foldover_endpoint::Endpoint::Memory(right.clone()),
            );
            return PairRun::prepare_on(inputs, endpoints, &mut proceed, &NoProgress);
        }
        if self.right_kind == RightKind::Local {
            return PairRun::prepare(inputs, &mut proceed, &NoProgress);
        }
        let server = sftp_server().expect("callers check for sftp-server");
        let right = foldover_endpoint::SftpEndpoint::spawn(
            &server,
            &[std::ffi::OsStr::new("-d"), std::ffi::OsStr::new("/")],
            self.right.path().as_os_str().as_bytes(),
        )
        .unwrap();
        let left = foldover_endpoint::LocalEndpoint::open(self.left.path()).unwrap();
        let endpoints = foldover_endpoint::EndpointPair::new(
            foldover_endpoint::Endpoint::Local(left),
            foldover_endpoint::Endpoint::Sftp(right),
        );
        PairRun::prepare_on(inputs, endpoints, &mut proceed, &NoProgress)
    }

    /// Run with an in-memory base that applies commits like the state store.
    fn run(&mut self, approval: Approval, context: RunContext) -> RunOutcome {
        self.run_at(approval, context, STARTED)
    }

    fn run_at(
        &mut self,
        approval: Approval,
        context: RunContext,
        started: std::time::SystemTime,
    ) -> RunOutcome {
        let prepared = self.prepare();
        let mut store = self.store();
        prepared
            .execute(
                approval,
                context,
                started,
                &mut |planned, commit| store.apply(planned, commit),
                &mut proceed,
                &NoProgress,
            )
            .unwrap()
    }

    fn store(&mut self) -> Store<'_> {
        Store {
            revision: self.revision,
            base: &mut self.base,
            identities: &mut self.identities,
            journal: &mut self.journal,
            continuation: self.continuation,
        }
    }

    /// A first run stands for the reviewed preview a person accepted.
    fn sync(&mut self) -> RunReport {
        let context = if self.identities.side(Side::Left).is_none() {
            RunContext::Reviewed
        } else {
            RunContext::Interactive
        };
        match self.run(Approval::default(), context) {
            RunOutcome::Ran(report) => report,
            RunOutcome::NeedsApproval(preview) => {
                panic!("unexpected approval request: {preview:?}")
            }
        }
    }
}

/// PLAN.md §4.10: what iCloud keeps only in the cloud is skipped in both
/// folders, folders with their contents, rather than downloaded; it is
/// never taken for a deletion, and syncs again once it is back.
#[test]
fn entries_kept_only_in_icloud_are_skipped_never_deleted() {
    let mut pair = fixture(SyncMode::Sync);
    let folders = [
        foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
        foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
    ];
    pair.memory = Some(folders.clone());
    let [left, right] = &folders;
    for file in [b"notes.txt".as_slice(), b"photos/a.jpg", b"photos/b.jpg"] {
        left.put_file(file, b"v1").unwrap();
    }
    pair.sync();
    assert_eq!(right.user_files().len(), 3);

    // Evicted on the left, and edited on the right meanwhile.
    left.evict(b"notes.txt");
    left.evict(b"photos");
    right.put_file(b"photos/a.jpg", b"v2").unwrap();
    right.put_file(b"photos/c.jpg", b"new").unwrap();
    let report = pair.sync();
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!((report.copied(), report.archived()), (0, 0));
    assert_eq!(right.user_files().len(), 4);

    // Downloaded again, it syncs as usual.
    left.download(b"photos");
    let report = pair.sync();
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!(report.copied(), 2);
    assert_eq!(left.user_files()[b"photos/a.jpg".as_slice()], b"v2");
    assert_eq!(left.user_files()[b"photos/c.jpg".as_slice()], b"new");
    assert_eq!(left.user_files()[b"notes.txt".as_slice()], b"v1");
}

#[test]
fn special_entries_protect_both_folders_and_the_base_while_other_files_sync() {
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixListener;

    for mode in [
        SyncMode::Sync,
        SyncMode::Mirror { source: Side::Left },
        SyncMode::Mirror {
            source: Side::Right,
        },
    ] {
        for side in [Side::Left, Side::Right] {
            let mut pair = fixture(mode);
            let source = match mode {
                SyncMode::Mirror {
                    source: Side::Right,
                } => pair.right.path(),
                _ => pair.left.path(),
            };
            fs::create_dir(source.join("folder")).unwrap();
            for name in ["entry", "folder/child", "notes.txt"] {
                fs::write(source.join(name), b"v1").unwrap();
            }
            pair.sync();
            let base = pair.base.clone();
            let (special, other) = match side {
                Side::Left => (pair.left.path(), pair.right.path()),
                Side::Right => (pair.right.path(), pair.left.path()),
            };

            // A socket can replace a tracked file or folder; neither is a deletion.
            fs::remove_file(special.join("entry")).unwrap();
            fs::remove_dir_all(special.join("folder")).unwrap();
            let _file_socket = UnixListener::bind(special.join("entry")).unwrap();
            let _folder_socket = UnixListener::bind(special.join("folder")).unwrap();
            fs::write(other.join("entry"), b"edited").unwrap();
            fs::write(other.join("folder/child"), b"edited").unwrap();
            fs::write(other.join("folder/new"), b"new").unwrap();
            let source = match mode {
                SyncMode::Mirror {
                    source: Side::Right,
                } => pair.right.path(),
                _ => pair.left.path(),
            };
            fs::write(source.join("notes.txt"), b"v2").unwrap();

            let preview = pair.prepare().preview();
            assert_eq!(
                preview
                    .items()
                    .iter()
                    .map(|item| item.path().clone())
                    .collect::<Vec<_>>(),
                [path(b"notes.txt")]
            );
            let report = pair.sync();
            assert!(report.failures().is_empty(), "{:?}", report.failures());
            assert_eq!((report.copied(), report.archived()), (1, 0));
            for name in [b"entry".as_slice(), b"folder", b"folder/child"] {
                assert_eq!(pair.base[&path(name)], base[&path(name)]);
            }
            assert!(!pair.base.contains_key(&path(b"folder/new")));
            let (special, other) = match side {
                Side::Left => (pair.left.path(), pair.right.path()),
                Side::Right => (pair.right.path(), pair.left.path()),
            };
            for name in ["entry", "folder"] {
                assert!(
                    fs::symlink_metadata(special.join(name))
                        .unwrap()
                        .file_type()
                        .is_socket()
                );
            }
            assert_eq!(fs::read(other.join("entry")).unwrap(), b"edited");
            assert_eq!(fs::read(other.join("folder/child")).unwrap(), b"edited");
            assert_eq!(fs::read(other.join("folder/new")).unwrap(), b"new");
            assert_eq!(fs::read(other.join("notes.txt")).unwrap(), b"v2");

            // A regular file at the path participates again on the next run.
            fs::remove_file(special.join("entry")).unwrap();
            fs::write(special.join("entry"), b"v1").unwrap();
            assert_eq!(pair.prepare().preview().items()[0].path(), &path(b"entry"));
        }
    }
}

#[test]
fn scan_errors_leave_affected_paths_alone_and_copy_independent_files() {
    use std::os::unix::fs::PermissionsExt;

    for right_kind in [RightKind::Local, RightKind::Sftp] {
        if right_kind == RightKind::Sftp && sftp_server().is_none() {
            eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
            continue;
        }
        for side in [Side::Left, Side::Right] {
            let mut pair = fixture(SyncMode::Mirror { source: Side::Left });
            pair.right_kind = right_kind;
            fs::create_dir(pair.left.path().join("private")).unwrap();
            fs::write(pair.left.path().join("private/keep"), b"original").unwrap();
            fs::write(pair.left.path().join("unreadable"), b"original").unwrap();
            pair.sync();
            let base = pair.base.clone();
            let affected = match side {
                Side::Left => pair.left.path(),
                Side::Right => pair.right.path(),
            };
            fs::write(affected.join("._metadata"), b"sidecar").unwrap();
            fs::set_permissions(affected.join("private"), fs::Permissions::from_mode(0o0)).unwrap();
            fs::set_permissions(affected.join("unreadable"), fs::Permissions::from_mode(0o0))
                .unwrap();
            fs::write(pair.left.path().join("safe"), b"copy me").unwrap();

            let preview = pair.prepare().preview();
            assert_eq!(preview.items().len(), 1, "{preview:?}");
            assert_eq!(preview.items()[0].path(), &path(b"safe"));
            assert_eq!(preview.failures().len(), 3);
            assert!(
                preview
                    .failures()
                    .iter()
                    .all(|failure| !failure.message().contains("SyncPath(["))
            );
            let report = pair.sync();
            assert_eq!(report.copied(), 1);
            assert_eq!(report.archived(), 0);
            assert_eq!(report.failures().len(), 3, "{:?}", report.failures());
            for name in [b"private".as_slice(), b"private/keep", b"unreadable"] {
                assert_eq!(pair.base[&path(name)], base[&path(name)]);
            }
            assert_eq!(
                fs::read(pair.right.path().join("safe")).unwrap(),
                b"copy me"
            );

            let affected = match side {
                Side::Left => pair.left.path(),
                Side::Right => pair.right.path(),
            };
            fs::set_permissions(affected.join("private"), fs::Permissions::from_mode(0o700))
                .unwrap();
            fs::set_permissions(
                affected.join("unreadable"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            assert_eq!(fs::read(affected.join("._metadata")).unwrap(), b"sidecar");
            fs::remove_file(affected.join("._metadata")).unwrap();
            assert!(pair.sync().failures().is_empty());
        }
    }
}

#[test]
fn an_unreadable_descendant_prevents_archiving_its_parent() {
    use std::os::unix::fs::PermissionsExt;

    let mut pair = fixture(SyncMode::Mirror { source: Side::Left });
    fs::create_dir(pair.left.path().join("folder")).unwrap();
    fs::write(pair.left.path().join("folder/keep"), b"original").unwrap();
    pair.sync();
    let base = pair.base.clone();
    fs::remove_dir_all(pair.left.path().join("folder")).unwrap();
    fs::set_permissions(
        pair.right.path().join("folder/keep"),
        fs::Permissions::from_mode(0o0),
    )
    .unwrap();
    fs::write(pair.left.path().join("safe"), b"copy me").unwrap();

    let report = pair.sync();
    assert_eq!((report.copied(), report.archived()), (1, 0));
    for name in [b"folder".as_slice(), b"folder/keep"] {
        assert_eq!(pair.base[&path(name)], base[&path(name)]);
    }
    fs::set_permissions(
        pair.right.path().join("folder/keep"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(
        fs::read(pair.right.path().join("folder/keep")).unwrap(),
        b"original"
    );
}

#[test]
fn unavailable_socket_paths_keep_the_baselines_unicode_spelling() {
    let mut pair = fixture(SyncMode::Sync);
    let composed = "caf\u{e9}";
    let decomposed = "cafe\u{301}";
    fs::create_dir(pair.left.path().join(composed)).unwrap();
    fs::write(pair.left.path().join(composed).join("child"), b"keep").unwrap();
    pair.sync();
    pair.base = pair
        .base
        .into_iter()
        .map(|(name, entry)| {
            let composed: String = std::str::from_utf8(name.as_bytes())
                .unwrap()
                .nfc()
                .collect();
            (path(composed.as_bytes()), entry)
        })
        .collect();
    fs::remove_dir_all(pair.left.path().join(composed)).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(pair.left.path().join(decomposed)).unwrap();
    let observe = |root| {
        foldover_endpoint::LocalEndpoint::open(root)
            .unwrap()
            .observe(foldover_types::MetadataPolicy::default(), &mut proceed)
            .unwrap()
    };
    let mut left = observe(pair.left.path());
    let right = observe(pair.right.path());
    let exact: BTreeSet<SyncPath> = unavailable(&left, &right, &pair.base, NameMatching::EXACT)
        .cloned()
        .collect();
    assert_eq!(exact, [path(decomposed.as_bytes())].into_iter().collect());
    let names = NameMatching::new(
        foldover_types::CaseMatching::Exact,
        UnicodeMatching::Normalized,
    );
    align_spellings(&mut left, &pair.base, names);
    assert_eq!(left.unavailable(), &[path(composed.as_bytes())]);
    let skipped: BTreeSet<SyncPath> = unavailable(&left, &right, &pair.base, names)
        .cloned()
        .collect();
    assert_eq!(
        skipped,
        [
            path(composed.as_bytes()),
            path(format!("{composed}/child").as_bytes())
        ]
        .into_iter()
        .collect()
    );
}

fn composed_baseline(observation: &Observation) -> BTreeMap<SyncPath, BaselineEntry> {
    observation
        .entries()
        .iter()
        .map(|(name, entry)| {
            let composed: String = std::str::from_utf8(name.as_bytes())
                .unwrap()
                .nfc()
                .collect();
            (
                path(composed.as_bytes()),
                BaselineEntry::new(entry.version(), entry.version()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn ambiguous_unicode_respellings_preserve_every_observed_entry() {
    let memory = foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default());
    for name in [
        "s\u{323}\u{307}",
        "\u{1e63}\u{307}",
        "cafe\u{301}",
        "Report",
    ] {
        memory.put_file(name.as_bytes(), name.as_bytes()).unwrap();
    }
    let endpoint = Endpoint::Memory(memory);
    let mut observation = endpoint
        .observe_from(
            foldover_types::MetadataPolicy::default(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let base = composed_baseline(&observation);
    let original = observation.versions();
    let names = NameMatching::new(
        foldover_types::CaseMatching::Exact,
        UnicodeMatching::Normalized,
    );
    align_spellings(&mut observation, &base, names);

    // Ambiguous aliases keep both versions; a unique alias still aligns.
    assert_eq!(observation.entries().len(), original.len());
    for name in ["s\u{323}\u{307}", "\u{1e63}\u{307}", "Report"] {
        assert_eq!(
            observation.entries()[&path(name.as_bytes())].version(),
            original[&path(name.as_bytes())]
        );
    }
    assert!(
        !observation
            .entries()
            .contains_key(&path("\u{1e69}".as_bytes()))
    );
    assert_eq!(
        observation.entries()[&path("caf\u{e9}".as_bytes())].version(),
        original[&path("cafe\u{301}".as_bytes())]
    );
}

/// The merge walks both trees in raw byte order: exact spellings are
/// preferred, a respelling is found between interleaved names, and a
/// case-only rename is never respelled.
#[test]
fn alignment_merges_interleaved_raw_names_and_prefers_exact_spellings() {
    let names = NameMatching::new(
        foldover_types::CaseMatching::Exact,
        UnicodeMatching::Normalized,
    );
    let memory = foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default());
    for name in ["Report", "a", "a-b", "a.txt", "a0", "caf\u{e9}", "report"] {
        memory.put_file(name.as_bytes(), name.as_bytes()).unwrap();
    }
    let endpoint = Endpoint::Memory(memory);
    let mut observation = endpoint
        .observe_from(
            foldover_types::MetadataPolicy::default(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    // The base knows the decomposed alias and the other names, but not
    // the composed spelling the folder shows.
    let mut base = BTreeMap::new();
    for name in ["Report", "a", "a-b", "a.txt", "a0"] {
        let version = observation.entries()[&path(name.as_bytes())].version();
        base.insert(
            path(name.as_bytes()),
            BaselineEntry::new(version, version).unwrap(),
        );
    }
    let alias = observation.entries()[&path("caf\u{e9}".as_bytes())].version();
    base.insert(
        path("cafe\u{301}".as_bytes()),
        BaselineEntry::new(alias, alias).unwrap(),
    );

    align_spellings(&mut observation, &base, names);

    // The composed alias maps back to the base's decomposed spelling.
    assert!(
        observation
            .entries()
            .contains_key(&path("cafe\u{301}".as_bytes()))
    );
    assert!(
        !observation
            .entries()
            .contains_key(&path("caf\u{e9}".as_bytes()))
    );
    // A case-only rename is a person's, not a respelling.
    for name in ["report", "Report"] {
        assert!(observation.entries().contains_key(&path(name.as_bytes())));
    }
    // Exact spellings stay exactly as observed.
    for name in ["a", "a-b", "a.txt", "a0"] {
        assert!(observation.entries().contains_key(&path(name.as_bytes())));
    }

    // An exact match wins: the base's other spelling is not used to
    // respell a name the folder already shows as the base knows it.
    let memory = foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default());
    memory.put_file("caf\u{e9}".as_bytes(), b"data").unwrap();
    let endpoint = Endpoint::Memory(memory);
    let mut observation = endpoint
        .observe_from(
            foldover_types::MetadataPolicy::default(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let version = observation.entries()[&path("caf\u{e9}".as_bytes())].version();
    let base = BTreeMap::from([
        (
            path("caf\u{e9}".as_bytes()),
            BaselineEntry::new(version, version).unwrap(),
        ),
        (
            path("cafe\u{301}".as_bytes()),
            BaselineEntry::new(version, version).unwrap(),
        ),
    ]);
    align_spellings(&mut observation, &base, names);
    assert!(
        observation
            .entries()
            .contains_key(&path("caf\u{e9}".as_bytes()))
    );
    assert_eq!(observation.entries().len(), 1);
}

/// The lookup-based alignment rule the sorted merge replaced, kept as an
/// equivalence oracle.
fn align_spellings_reference(
    observation: &mut Observation,
    base: &BTreeMap<SyncPath, BaselineEntry>,
    names: NameMatching,
) {
    if names.unicode() != UnicodeMatching::Normalized {
        return;
    }
    let composed = |path: &SyncPath| -> Option<String> {
        let text = std::str::from_utf8(path.as_bytes()).ok()?;
        Some(text.nfc().collect())
    };
    let mut missing: BTreeMap<String, Option<&SyncPath>> = BTreeMap::new();
    for path in base.keys() {
        if observation.entries().contains_key(path) {
            continue;
        }
        if let Some(key) = composed(path) {
            missing
                .entry(key)
                .and_modify(|known| *known = None)
                .or_insert(Some(path));
        }
    }
    if missing.is_empty() {
        return;
    }
    let respelled: Vec<(SyncPath, SyncPath)> = observation
        .entries()
        .keys()
        .chain(observation.unavailable())
        .filter(|path| !base.contains_key(*path))
        .filter_map(|path| {
            let known = missing.get(&composed(path)?)?.as_ref()?;
            Some((path.clone(), (*known).clone()))
        })
        .collect();
    let mut destinations: BTreeMap<&SyncPath, usize> = BTreeMap::new();
    for (_, to) in &respelled {
        *destinations.entry(to).or_default() += 1;
    }
    for (from, to) in &respelled {
        if destinations.get(to) == Some(&1) {
            observation.respell(from, to.clone());
        }
    }
}

/// The sorted merge must decide exactly what the original lookup rule
/// decided, including an unavailable alias, an ambiguous composed pair
/// and an exact match beside a respelling.
#[test]
fn alignment_merge_matches_the_lookup_rule_with_unavailable_names() {
    let names = NameMatching::new(
        foldover_types::CaseMatching::Exact,
        UnicodeMatching::Normalized,
    );
    let files = [
        "a",
        "a-b",
        "a.txt",
        "a0",
        "plain",
        "other/deep",
        "caf\u{e9}",
        "s\u{323}\u{307}",
        "\u{1e63}\u{307}",
        "Report",
        "report",
        "unavail\u{e9}",
    ];
    let observe = || {
        let memory = foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default());
        for name in files {
            memory.put_file(name.as_bytes(), name.as_bytes()).unwrap();
        }
        memory.evict("unavail\u{e9}".as_bytes());
        Endpoint::Memory(memory)
            .observe_from(
                foldover_types::MetadataPolicy::default(),
                &Filter::none(),
                &BTreeMap::new(),
                &mut proceed,
                &mut |_| {},
            )
            .unwrap()
    };
    let first = observe();
    let mut merged = observe();
    let mut expected = observe();
    let version =
        |observation: &Observation, name: &[u8]| observation.entries()[&path(name)].version();
    let mut base = BTreeMap::new();
    for name in ["a", "a-b", "a.txt", "a0", "plain", "other/deep", "Report"] {
        let entry = version(&first, name.as_bytes());
        base.insert(
            path(name.as_bytes()),
            BaselineEntry::new(entry, entry).unwrap(),
        );
    }
    let filler = version(&first, b"a");
    for name in ["cafe\u{301}", "\u{1e69}", "unavaile\u{301}"] {
        base.insert(
            path(name.as_bytes()),
            BaselineEntry::new(filler, filler).unwrap(),
        );
    }

    align_spellings(&mut merged, &base, names);
    align_spellings_reference(&mut expected, &base, names);

    let summarized = |observation: &Observation| {
        (
            observation
                .entries()
                .iter()
                .map(|(path, entry)| (path.clone(), entry.version()))
                .collect::<BTreeMap<_, _>>(),
            observation.unavailable().to_vec(),
        )
    };
    assert_eq!(summarized(&merged), summarized(&expected));
    // The scenario respells the unique alias, including an unavailable
    // one, and leaves the ambiguous pair alone.
    assert!(
        merged
            .entries()
            .contains_key(&path("cafe\u{301}".as_bytes()))
    );
    assert!(
        merged
            .unavailable()
            .contains(&path("unavaile\u{301}".as_bytes()))
    );
    assert!(
        merged
            .entries()
            .contains_key(&path("s\u{323}\u{307}".as_bytes()))
    );
    assert!(
        merged
            .entries()
            .contains_key(&path("\u{1e63}\u{307}".as_bytes()))
    );
    assert!(!merged.entries().contains_key(&path("\u{1e69}".as_bytes())));
}

/// PLAN.md §5.3 allows five seconds for planning 500k paths after a scan.
/// This narrower phase must fit that budget even for 50k respelled names.
#[test]
#[ignore = "performance budget; run explicitly in release mode on an idle host"]
fn unicode_respelling_prepare_budget() {
    const ENTRIES: usize = 50_000;
    const BUDGET: Duration = Duration::from_secs(5);
    let memory = foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default());
    for index in 0..ENTRIES {
        memory
            .put_file(format!("cafe\u{301}-{index:05}").as_bytes(), b"data")
            .unwrap();
    }
    let mut observation = Endpoint::Memory(memory)
        .observe_from(
            foldover_types::MetadataPolicy::default(),
            &Filter::none(),
            &BTreeMap::new(),
            &mut proceed,
            &mut |_| {},
        )
        .unwrap();
    let base = composed_baseline(&observation);
    let names = NameMatching::new(
        foldover_types::CaseMatching::Exact,
        UnicodeMatching::Normalized,
    );

    let started = std::time::Instant::now();
    align_spellings(&mut observation, &base, names);
    let elapsed = started.elapsed();
    eprintln!("Aligned {ENTRIES} Unicode names in {elapsed:?}");
    assert!(
        elapsed < BUDGET,
        "Unicode alignment exceeded {BUDGET:?}: {elapsed:?}"
    );
    assert!(observation.entries().keys().eq(base.keys()));
}

#[test]
fn unavailable_aliases_are_skipped_before_the_first_sync() {
    use foldover_types::CaseMatching;

    for (names, unavailable, counterpart) in [
        (
            NameMatching::new(CaseMatching::Exact, UnicodeMatching::Normalized),
            "cafe\u{301}",
            "caf\u{e9}",
        ),
        (
            NameMatching::new(CaseMatching::Insensitive, UnicodeMatching::Exact),
            "Socket",
            "socket",
        ),
    ] {
        let mut pair = fixture(SyncMode::Mirror { source: Side::Left });
        let folders = [
            foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks {
                names,
                ..foldover_sim::Quirks::default()
            }),
            foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
        ];
        pair.memory = Some(folders.clone());
        let [left, right] = &folders;
        left.put_file(unavailable.as_bytes(), b"unreadable")
            .unwrap();
        left.evict(unavailable.as_bytes());
        right.put_file(counterpart.as_bytes(), b"keep").unwrap();
        let sibling = format!("{counterpart}-notes");
        left.put_file(sibling.as_bytes(), b"sync").unwrap();

        let preview = pair.prepare().preview();
        assert_eq!(preview.items().len(), 1);
        assert_eq!(preview.items()[0].path(), &path(sibling.as_bytes()));
        let report = pair.sync();
        assert!(report.failures().is_empty(), "{:?}", report.failures());
        assert_eq!((report.copied(), report.archived()), (1, 0));
        assert_eq!(right.user_files()[counterpart.as_bytes()], b"keep");
        assert_eq!(right.user_files()[sibling.as_bytes()], b"sync");
    }
}

#[test]
fn a_socket_canary_stops_before_writes_without_claiming_it_is_in_icloud() {
    let mut pair = fixture(SyncMode::Sync);
    let _socket = std::os::unix::net::UnixListener::bind(pair.left.path().join("canary")).unwrap();
    fs::write(pair.left.path().join("notes.txt"), b"keep").unwrap();
    pair.canary = Some(path(b"canary"));
    let error = pair
        .prepare()
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |_, _| panic!("an unavailable canary must prevent every write"),
            &mut proceed,
            &NoProgress,
        )
        .unwrap_err();
    assert!(matches!(
        error,
        RunError::CanaryUnavailable {
            side: Side::Left,
            ..
        }
    ));
    assert!(!error.to_string().contains("only in iCloud"));
    assert!(!pair.right.path().join("notes.txt").exists());
    assert!(!pair.left.path().join(".foldover").exists());
}

/// Review of dataless entries: an evicted canary stopped every run as
/// missing, telling a person to put back a file that was there.
#[test]
fn a_canary_kept_only_in_icloud_stops_the_run_and_says_so() {
    // Evicted alone, or with the folder that holds it.
    for (canary, evicted) in [
        (&b"canary.txt"[..], &b"canary.txt"[..]),
        (b"proof/canary.txt", b"proof"),
    ] {
        let mut pair = fixture(SyncMode::Sync);
        let folders = [
            foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
            foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
        ];
        pair.memory = Some(folders.clone());
        let [left, _] = &folders;
        left.put_file(canary, b"here").unwrap();
        pair.sync();
        pair.canary = Some(path(canary));

        left.evict(evicted);
        let error = pair
            .prepare()
            .execute(
                Approval::default(),
                RunContext::Interactive,
                STARTED,
                &mut |_, _| panic!("nothing may commit"),
                &mut proceed,
                &NoProgress,
            )
            .unwrap_err();
        assert!(
            matches!(
                error,
                RunError::CanaryUnavailable {
                    side: Side::Left,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}

#[test]
fn first_sync_copies_both_ways_and_a_second_run_has_nothing_to_do() {
    let mut pair = fixture(SyncMode::Sync);
    fs::create_dir(pair.left.path().join("photos")).unwrap();
    fs::write(pair.left.path().join("photos/a.jpg"), b"a").unwrap();
    fs::write(pair.right.path().join("notes.txt"), b"n").unwrap();

    let report = pair.sync();
    assert_eq!(report.copied(), 3);
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!(
        fs::read(pair.right.path().join("photos/a.jpg")).unwrap(),
        b"a"
    );
    assert_eq!(fs::read(pair.left.path().join("notes.txt")).unwrap(), b"n");
    assert_eq!(pair.base.len(), 3);

    assert!(pair.prepare().preview().items().is_empty());
}

#[test]
fn edits_replace_and_archive_and_deletions_propagate_to_the_archive() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("edit"), b"v1").unwrap();
    fs::write(pair.left.path().join("delete"), b"d").unwrap();
    pair.sync();

    fs::write(pair.left.path().join("edit"), b"v2").unwrap();
    fs::remove_file(pair.right.path().join("delete")).unwrap();
    let preview = pair.prepare().preview();
    assert_eq!(
        preview
            .items()
            .iter()
            .map(|item| (item.path().clone(), item.action()))
            .collect::<Vec<_>>(),
        [
            (path(b"delete"), Action::Archive { on: Side::Left }),
            (
                path(b"edit"),
                Action::Copy {
                    to: Side::Right,
                    change: ChangeKind::ReplaceContent
                }
            ),
        ]
    );
    // Only copies move data; an archive moves nothing between folders.
    assert_eq!(
        preview
            .items()
            .iter()
            .map(PreviewItem::bytes)
            .collect::<Vec<_>>(),
        [0, 2]
    );

    let report = pair.sync();
    assert_eq!((report.copied(), report.archived()), (1, 1));
    // The replaced version went to the right archive, the removed file to the left.
    assert_eq!(report.archived_in(), SideCounts { left: 1, right: 1 });
    assert_eq!(fs::read(pair.right.path().join("edit")).unwrap(), b"v2");
    assert_eq!(
        fs::read(
            pair.right
                .path()
                .join(".foldover/archive")
                .join(report.archive())
                .join("edit")
        )
        .unwrap(),
        b"v1"
    );
    assert!(!pair.left.path().join("delete").exists());
    assert_eq!(
        fs::read(
            pair.left
                .path()
                .join(".foldover/archive")
                .join(report.archive())
                .join("delete")
        )
        .unwrap(),
        b"d"
    );
    assert!(!pair.base.contains_key(&path(b"delete")));
    assert!(pair.prepare().preview().items().is_empty());
}

/// A report counts the entries each folder's archive holds for its run,
/// so a client can tell which runs hold files without listing archives.
#[test]
fn runs_and_undos_count_what_they_leave_in_each_archive() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("a-side"), b"v1").unwrap();
    fs::write(right.join("b-side"), b"v1").unwrap();
    pair.sync();

    // Each folder edits its own file and gains one. Nothing is removed.
    fs::write(left.join("a-side"), b"v2").unwrap();
    fs::write(right.join("b-side"), b"v2").unwrap();
    fs::write(left.join("a-new"), b"n").unwrap();
    fs::write(right.join("b-new"), b"n").unwrap();
    let report = pair.sync();
    assert_eq!(
        (report.copied(), report.archived(), report.recovered()),
        (4, 0, 0)
    );
    // `archived` alone would say no archive holds anything.
    assert_eq!(report.archived_in(), SideCounts { left: 1, right: 1 });

    let undo = pair.undo_at(at(1));
    assert_eq!((undo.removed(), undo.restored()), (2, 2));
    // The undo's archive holds, on each side, the file the run created
    // and the version it moved to put the earlier one back.
    assert_eq!(undo.archived_in(), SideCounts { left: 2, right: 2 });
    for (folder, names) in [(&left, ["b-new", "b-side"]), (&right, ["a-new", "a-side"])] {
        let mut listed: Vec<_> =
            fs::read_dir(folder.join(".foldover/archive").join(undo.archive()))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
        listed.sort();
        assert_eq!(listed, names);
    }
}

#[test]
fn runs_started_together_keep_separate_archives() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("file"), b"v1").unwrap();
    pair.sync();

    fs::write(pair.left.path().join("file"), b"v2").unwrap();
    let first = pair.sync();
    fs::write(pair.left.path().join("file"), b"v3").unwrap();
    let second = pair.sync();

    assert_ne!(first.archive(), second.archive());
    assert_eq!(
        fs::read(
            pair.right
                .path()
                .join(".foldover/archive")
                .join(first.archive())
                .join("file")
        )
        .unwrap(),
        b"v1"
    );
    assert_eq!(
        fs::read(
            pair.right
                .path()
                .join(".foldover/archive")
                .join(second.archive())
                .join("file")
        )
        .unwrap(),
        b"v2"
    );
}

#[test]
fn conflicts_are_reported_and_both_versions_stay_untouched() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("file"), b"base").unwrap();
    pair.sync();
    fs::write(pair.left.path().join("file"), b"left").unwrap();
    fs::write(pair.right.path().join("file"), b"right").unwrap();

    let report = pair.sync();
    assert_eq!(
        report.conflicts(),
        [(path(b"file"), ConflictKind::BothChanged)]
    );
    assert_eq!(fs::read(pair.left.path().join("file")).unwrap(), b"left");
    assert_eq!(fs::read(pair.right.path().join("file")).unwrap(), b"right");
}

/// Cancels as soon as the plan is announced, so the copy loop stops
/// before its first write: an abort with nothing committed.
struct CancelAfterPlan {
    planned: std::cell::Cell<bool>,
}

impl RunProgress for CancelAfterPlan {
    fn observed(&self, _: Side, _: ObserveStep) {}
    fn planned(&self, _: u64, _: u64) {
        self.planned.set(true);
    }
    fn applied(&self, _: u64) {}
    fn waiting(&self, _: Option<&str>) {}
}

/// PLAN.md §3.6: a pair is past its first run only once a run
/// completes. A run stopped before its first write used to record the
/// identities all the same, so every later run — scheduled ones
/// included — skipped the first-run review gate.
#[test]
fn an_aborted_run_keeps_its_opted_in_review_gate() {
    let mut pair = fixture(SyncMode::Sync);
    pair.review_policy = ReviewPolicy::Required;
    fs::write(pair.left.path().join("notes"), b"content").unwrap();
    let cancel = CancelAfterPlan {
        planned: std::cell::Cell::new(false),
    };
    let prepared = pair.prepare();
    let mut store = pair.store();
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |revision, commit| store.apply(revision, commit),
            &mut || {
                if cancel.planned.get() {
                    ScanControl::Cancel
                } else {
                    ScanControl::Continue
                }
            },
            &cancel,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("a stopped run reports itself, not an approval request")
    };
    assert_eq!(report.completion(), Completion::Cancelled);
    assert!(
        !pair.right.path().join("notes").exists(),
        "a cancelled first run must not have written notes to the right side"
    );

    // Nothing completed, so the pair is still on its first run.
    assert!(pair.identities.side(Side::Left).is_none());
    assert!(pair.identities.side(Side::Right).is_none());
    assert!(matches!(
        pair.run(Approval::default(), RunContext::Unattended),
        RunOutcome::NeedsApproval(_)
    ));
}

/// The other half of the gate: a first run that completes records the
/// identities, so unattended runs may start (PLAN.md §3.6).
#[test]
fn a_completed_first_run_records_its_identities() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("notes"), b"content").unwrap();
    pair.sync();

    assert!(pair.identities.side(Side::Left).is_some());
    assert!(pair.identities.side(Side::Right).is_some());
    let RunOutcome::Ran(report) = pair.run(Approval::default(), RunContext::Unattended) else {
        panic!("a synced pair runs unattended without a fresh review")
    };
    assert_eq!(report.completion(), Completion::Finished);
}

#[test]
fn batched_first_runs_reopen_safely_before_the_identity_commit() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    // Leave work beyond the first batch and the copies still in flight.
    let count = 2 * COMMIT_BATCH;
    for index in 0..count {
        fs::write(left.join(format!("file-{index}")), b"content").unwrap();
    }
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let pair = engine
        .create_pair(
            &PairDraft::new("Batched".into(), root(&left), root(&right), SyncMode::Sync).unwrap(),
        )
        .unwrap();
    let prepared = PairRun::prepare(
        engine.run_inputs(pair.id()).unwrap(),
        &mut proceed,
        &NoProgress,
    )
    .unwrap();
    let mut batches = 0;
    let mut refused_identities = false;
    // Model a stop after durable batches, before the first-run marker lands.
    let result = prepared.execute(
        Approval::default(),
        RunContext::Reviewed,
        STARTED,
        &mut |revision, commit| {
            if matches!(commit, Commit::Identities { .. }) {
                refused_identities = true;
                return Err(crate::Error::StaleRevision);
            }
            engine.commit_run(pair.id(), revision, commit)?;
            if matches!(commit, Commit::Base { .. }) {
                batches += 1;
            }
            Ok(())
        },
        &mut proceed,
        &NoProgress,
    );
    assert!(matches!(
        result,
        Err(RunError::Commit(crate::Error::StaleRevision))
    ));
    assert!(refused_identities);
    assert!(
        batches >= 2,
        "expected multiple durable batches, got {batches}"
    );
    drop(engine);

    let mut engine = crate::Engine::open(&location).unwrap();
    assert_eq!(engine.pair(pair.id()).unwrap().revision(), pair.revision());
    assert_eq!(engine.run_inputs(pair.id()).unwrap().base.len(), count);
    assert!(!engine.first_synced(pair.id()).unwrap());
    // The same stored revision resumes and records identities without mandatory review.
    for context in [RunContext::Reviewed, RunContext::Unattended] {
        let prepared = PairRun::prepare(
            engine.run_inputs(pair.id()).unwrap(),
            &mut proceed,
            &NoProgress,
        )
        .unwrap();
        let RunOutcome::Ran(report) = prepared
            .execute(
                Approval::default(),
                context,
                STARTED,
                &mut |revision, commit| engine.commit_run(pair.id(), revision, commit),
                &mut proceed,
                &NoProgress,
            )
            .unwrap()
        else {
            panic!("reviewed completion must unlock unattended runs")
        };
        assert_eq!(report.completion(), Completion::Finished);
        assert!(engine.first_synced(pair.id()).unwrap());
    }
}

#[test]
fn captured_run_inputs_decode_like_the_wrapper() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let pair = engine
        .create_pair(
            &PairDraft::new("Captured".into(), root(&left), root(&right), SyncMode::Sync).unwrap(),
        )
        .unwrap();

    let version = EntryVersion::new(
        EntryContent::File(Digest::from_bytes([3; Digest::BYTE_LEN])),
        Digest::from_bytes([4; Digest::BYTE_LEN]),
    );
    let base_path = path(b"file");
    engine
        .commit_run(
            pair.id(),
            pair.revision(),
            Commit::Base {
                run: "run",
                identities: FOLDERS,
                updates: &[BaseUpdate::Record(
                    base_path.clone(),
                    BaselineEntry::new(version, version).unwrap(),
                )],
                journal: &[],
                observed: &[],
                forgotten: &[],
            },
        )
        .unwrap();
    let left_entry = SnapshotEntry {
        path: path(b"left"),
        fingerprint: [0; 20].to_vec(),
        version,
    };
    let right_entry = SnapshotEntry {
        path: path(b"right"),
        fingerprint: [0; 20].to_vec(),
        version,
    };
    engine
        .store_snapshot(
            pair.id(),
            pair.revision(),
            Side::Left,
            std::slice::from_ref(&left_entry),
        )
        .unwrap();
    engine
        .store_snapshot(
            pair.id(),
            pair.revision(),
            Side::Right,
            std::slice::from_ref(&right_entry),
        )
        .unwrap();
    let resolution = Resolution::new(Side::Right, Some(version), None);
    engine
        .record_resolution(pair.id(), pair.revision(), &path(b"conflict"), resolution)
        .unwrap();

    let wrapper = engine.run_inputs(pair.id()).unwrap();
    let pending = engine.capture_run_inputs(pair.id()).unwrap();
    assert_eq!(pending.configuration(), wrapper.configuration());
    let decoded = pending.decode().unwrap();
    assert_eq!(decoded.pair, wrapper.pair);
    assert_eq!(decoded.base, wrapper.base);
    assert_eq!(decoded.identities, wrapper.identities);
    assert_eq!(decoded.resolutions, wrapper.resolutions);
    assert_eq!(decoded.left_snapshot, wrapper.left_snapshot);
    assert_eq!(decoded.right_snapshot, wrapper.right_snapshot);
    assert_eq!(decoded.reach.state(), wrapper.reach.state());
    assert_eq!(decoded.skips, wrapper.skips);
    let observed = ObservedEntry::restore(version, &[0; 20]).unwrap();
    assert_eq!(decoded.left_snapshot[&path(b"left")], observed);
    assert_eq!(decoded.right_snapshot[&path(b"right")], observed);
}

#[test]
fn captured_inputs_stay_at_their_revision_when_the_config_moves() {
    let directory = tempfile::tempdir().unwrap();
    let paths = ["a", "b", "c"].map(|name| directory.path().join(name));
    for path in &paths {
        fs::create_dir(path).unwrap();
    }
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let pair = engine
        .create_pair(
            &PairDraft::new(
                "Captured".into(),
                root(&paths[0]),
                root(&paths[1]),
                SyncMode::Sync,
            )
            .unwrap(),
        )
        .unwrap();
    let version = EntryVersion::new(
        EntryContent::Directory,
        Digest::from_bytes([5; Digest::BYTE_LEN]),
    );
    let base_path = path(b"file");
    engine
        .commit_run(
            pair.id(),
            pair.revision(),
            Commit::Base {
                run: "run",
                identities: FOLDERS,
                updates: &[BaseUpdate::Record(
                    base_path.clone(),
                    BaselineEntry::new(version, version).unwrap(),
                )],
                journal: &[],
                observed: &[],
                forgotten: &[],
            },
        )
        .unwrap();
    let pending = engine.capture_run_inputs(pair.id()).unwrap();

    // A new revision lands between capture and decode.
    let moved = PairDraft::new(
        "Moved".into(),
        root(&paths[2]),
        root(&paths[1]),
        SyncMode::Sync,
    )
    .unwrap();
    let updated = engine
        .update_pair(pair.id(), pair.revision(), &moved)
        .unwrap();
    assert_eq!(updated.revision(), pair.revision() + 1);

    // The decoded run still reads its captured configuration and base.
    let decoded = pending.decode().unwrap();
    assert_eq!(decoded.pair, pair);
    assert_eq!(decoded.base.len(), 1);
    assert_eq!(
        decoded.base[&base_path],
        BaselineEntry::new(version, version).unwrap()
    );
    // Committing the captured run against the new revision is stale.
    assert!(matches!(
        engine.commit_run(
            pair.id(),
            pair.revision(),
            Commit::Base {
                run: "run",
                identities: FOLDERS,
                updates: &[],
                journal: &[],
                observed: &[],
                forgotten: &[],
            },
        ),
        Err(crate::Error::StaleRevision)
    ));
    assert_eq!(engine.run_inputs(pair.id()).unwrap().pair, updated);
}

#[test]
fn captured_inputs_survive_pair_removal() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let pair = engine
        .create_pair(
            &PairDraft::new("Captured".into(), root(&left), root(&right), SyncMode::Sync).unwrap(),
        )
        .unwrap();
    let version = EntryVersion::new(
        EntryContent::Directory,
        Digest::from_bytes([5; Digest::BYTE_LEN]),
    );
    let base_path = path(b"file");
    engine
        .commit_run(
            pair.id(),
            pair.revision(),
            Commit::Base {
                run: "run",
                identities: FOLDERS,
                updates: &[BaseUpdate::Record(
                    base_path.clone(),
                    BaselineEntry::new(version, version).unwrap(),
                )],
                journal: &[],
                observed: &[],
                forgotten: &[],
            },
        )
        .unwrap();
    let entry = SnapshotEntry {
        path: path(b"left"),
        fingerprint: [0; 20].to_vec(),
        version,
    };
    engine
        .store_snapshot(
            pair.id(),
            pair.revision(),
            Side::Left,
            std::slice::from_ref(&entry),
        )
        .unwrap();
    let pending = engine.capture_run_inputs(pair.id()).unwrap();

    // The primary removes the pair after the inputs were captured.
    engine.remove_pair(pair.id(), pair.revision()).unwrap();

    let decoded = pending.decode().unwrap();
    assert_eq!(decoded.pair, pair);
    assert_eq!(
        decoded.base[&base_path],
        BaselineEntry::new(version, version).unwrap()
    );
    assert_eq!(decoded.left_snapshot.len(), 1);
    assert!(decoded.left_snapshot.contains_key(&path(b"left")));
}

#[test]
fn captured_snapshots_skip_unreadable_fingerprints() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let pair = engine
        .create_pair(
            &PairDraft::new("Captured".into(), root(&left), root(&right), SyncMode::Sync).unwrap(),
        )
        .unwrap();
    let version = EntryVersion::new(
        EntryContent::Directory,
        Digest::from_bytes([6; Digest::BYTE_LEN]),
    );
    let entries = [
        SnapshotEntry {
            path: path(b"kept"),
            fingerprint: [0; 20].to_vec(),
            version,
        },
        SnapshotEntry {
            path: path(b"malformed"),
            fingerprint: Vec::new(),
            version,
        },
    ];
    engine
        .store_snapshot(pair.id(), pair.revision(), Side::Left, &entries)
        .unwrap();

    let decoded = engine
        .capture_run_inputs(pair.id())
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(decoded.left_snapshot.len(), 1);
    assert!(decoded.left_snapshot.contains_key(&path(b"kept")));
    assert_eq!(
        decoded.left_snapshot,
        engine.run_inputs(pair.id()).unwrap().left_snapshot
    );
}

#[test]
fn snapshot_iter_streams_sorted_rows_and_store_snapshot_iter_persists_a_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    for index in 0..600 {
        fs::write(left.join(format!("file-{index:04}")), b"content").unwrap();
        fs::write(right.join(format!("file-{index:04}")), b"content").unwrap();
    }
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let pair = engine
        .create_pair(
            &PairDraft::new("Streamed".into(), root(&left), root(&right), SyncMode::Sync).unwrap(),
        )
        .unwrap();
    let prepared = PairRun::prepare(
        engine.run_inputs(pair.id()).unwrap(),
        &mut proceed,
        &NoProgress,
    )
    .unwrap();

    // The lazy iterator is the same sorted, unique effective observation as
    // the collecting wrapper.
    let expected = prepared.snapshot(Side::Left);
    assert_eq!(expected.len(), 600);
    let streamed: Vec<_> = prepared.snapshot_iter(Side::Left).collect();
    assert_eq!(expected, streamed);
    assert!(expected.windows(2).all(|rows| rows[0].path < rows[1].path));

    // Only the taken prefix reaches the table through the engine and store.
    engine
        .store_snapshot_iter(
            pair.id(),
            pair.revision(),
            Side::Left,
            prepared.snapshot_iter(Side::Left).take(5),
        )
        .unwrap();
    let decoded = engine.run_inputs(pair.id()).unwrap();
    assert_eq!(decoded.left_snapshot.len(), 5);
    assert_eq!(
        decoded.left_snapshot.keys().cloned().collect::<Vec<_>>(),
        expected[..5]
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>()
    );

    // The full iterator round-trips through the store.
    engine
        .store_snapshot_iter(
            pair.id(),
            pair.revision(),
            Side::Right,
            prepared.snapshot_iter(Side::Right),
        )
        .unwrap();
    let decoded = engine.run_inputs(pair.id()).unwrap();
    let right_paths = prepared
        .snapshot(Side::Right)
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        decoded.right_snapshot.keys().cloned().collect::<Vec<_>>(),
        right_paths
    );

    // Unsorted iterator input is rejected and leaves the stored side alone.
    let mut reversed = expected.clone();
    reversed.reverse();
    assert!(
        engine
            .store_snapshot_iter(pair.id(), pair.revision(), Side::Left, reversed)
            .is_err()
    );
    let decoded = engine.run_inputs(pair.id()).unwrap();
    assert_eq!(decoded.left_snapshot.len(), 5);
}

#[test]
fn mass_deletions_need_approval_and_unattended_runs_stop() {
    let mut pair = fixture(SyncMode::Sync);
    // One file stays, so the emptied-folder gate does not decide this.
    for index in 0..=60 {
        fs::write(pair.left.path().join(format!("{index}")), b"x").unwrap();
    }
    pair.sync();
    for index in 0..60 {
        fs::remove_file(pair.right.path().join(format!("{index}"))).unwrap();
    }

    let RunOutcome::NeedsApproval(preview) = pair.run(Approval::default(), RunContext::Interactive)
    else {
        panic!("expected an approval request");
    };
    assert_eq!(preview.deletions(Side::Left).deletions(), 60);
    // Every file plus the identity folder survives the refused run.
    assert_eq!(fs::read_dir(pair.left.path()).unwrap().count(), 62);
    assert!(matches!(
        pair.run(Approval::new(60, 0), RunContext::Unattended),
        RunOutcome::NeedsApproval(_)
    ));
    assert!(matches!(
        pair.run(Approval::new(59, 0), RunContext::Interactive),
        RunOutcome::NeedsApproval(_)
    ));

    let RunOutcome::Ran(report) = pair.run(Approval::new(60, 0), RunContext::Interactive) else {
        panic!("approved deletions should run");
    };
    assert_eq!(report.archived(), 60);
}

#[test]
fn mirror_archives_target_extras_and_backup_keeps_them() {
    let mut mirror = fixture(SyncMode::Mirror { source: Side::Left });
    mirror.review_policy = ReviewPolicy::Required;
    fs::write(mirror.left.path().join("kept"), b"k").unwrap();
    fs::write(mirror.right.path().join("extra"), b"e").unwrap();
    // A first run waits for a reviewed preview (§3.2, §3.6).
    assert!(matches!(
        mirror.run(Approval::default(), RunContext::Interactive),
        RunOutcome::NeedsApproval(_)
    ));
    assert!(mirror.right.path().join("extra").exists());
    let RunOutcome::Ran(report) = mirror.run(Approval::new(0, 1), RunContext::Reviewed) else {
        panic!("a reviewed approval runs the mirror")
    };
    assert_eq!((report.copied(), report.archived()), (1, 1));
    assert!(!mirror.right.path().join("extra").exists());
    assert!(
        mirror
            .right
            .path()
            .join(".foldover/archive")
            .join(report.archive())
            .join("extra")
            .exists()
    );

    let mut backup = fixture(SyncMode::Backup { source: Side::Left });
    fs::write(backup.left.path().join("kept"), b"k").unwrap();
    fs::write(backup.right.path().join("extra"), b"e").unwrap();
    let report = backup.sync();
    assert_eq!((report.copied(), report.archived()), (1, 0));
    assert!(backup.right.path().join("extra").exists());
}

#[test]
fn a_changed_pair_revision_stops_the_run() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("file"), b"x").unwrap();
    let prepared = pair.prepare();
    pair.revision = 2;
    let result = prepared.execute(
        Approval::default(),
        RunContext::Reviewed,
        STARTED,
        &mut |planned, _| {
            if planned == pair.revision {
                Ok(())
            } else {
                Err(crate::Error::StaleRevision)
            }
        },
        &mut proceed,
        &NoProgress,
    );
    assert!(matches!(
        result,
        Err(RunError::Commit(crate::Error::StaleRevision))
    ));
}

#[test]
fn failed_folders_skip_their_contents_and_later_runs_recover_leftovers() {
    let mut pair = fixture(SyncMode::Mirror { source: Side::Left });
    fs::create_dir(pair.left.path().join("folder")).unwrap();
    fs::write(pair.left.path().join("folder/file"), b"x").unwrap();
    // A file where the folder must go makes its creation fail.
    let prepared = pair.prepare();
    fs::write(pair.right.path().join("folder"), b"blocker").unwrap();
    let mut base = BTreeMap::new();
    let RunOutcome::Ran(report) = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |_, commit| {
                if let Commit::Base { updates, .. } = commit {
                    for update in updates {
                        if let BaseUpdate::Record(path, entry) = update {
                            base.insert(path.clone(), *entry);
                        }
                    }
                }
                Ok(())
            },
            &mut proceed,
            &NoProgress,
        )
        .unwrap()
    else {
        panic!("expected a run");
    };
    assert_eq!(report.failures().len(), 1);
    assert_eq!(report.failures()[0].path(), Some(&path(b"folder")));
    assert!(base.is_empty());
    assert_eq!(
        fs::read(pair.right.path().join("folder")).unwrap(),
        b"blocker"
    );

    fs::remove_file(pair.right.path().join("folder")).unwrap();
    fs::write(pair.right.path().join(".foldover-tmp-left"), b"displaced").unwrap();
    let report = pair.sync();
    assert_eq!((report.copied(), report.recovered()), (2, 1));
    assert_eq!(report.archived_in(), SideCounts { left: 0, right: 1 });
    assert_eq!(
        fs::read(
            pair.right
                .path()
                .join(".foldover/archive")
                .join(report.archive())
                .join(".foldover-tmp-left")
        )
        .unwrap(),
        b"displaced"
    );
}

/// A failed write suppresses its own subtree, at component boundaries only:
/// `a/x` waits for another run, while `a-b`, `a.txt` and `a0` sync.
#[test]
fn failed_writes_skip_only_their_own_subtrees() {
    let pair = fixture(SyncMode::Backup { source: Side::Left });
    let left = pair.left.path().to_owned();
    let right = pair.right.path().to_owned();
    fs::create_dir(left.join("a")).unwrap();
    fs::write(left.join("a/x"), b"x").unwrap();
    for (folder, file) in [("a-b", "y"), ("a.txt", "z"), ("a0", "w")] {
        fs::create_dir(left.join(folder)).unwrap();
        fs::write(left.join(folder).join(file), b"keep").unwrap();
    }
    // Prepare, then occupy the new folder's path so its creation fails.
    let prepared = pair.prepare();
    fs::write(right.join("a"), b"blocker").unwrap();
    let mut forgotten = Vec::new();
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |_, commit| {
                if let Commit::Base {
                    forgotten: paths, ..
                } = commit
                {
                    forgotten.extend_from_slice(paths);
                }
                Ok(())
            },
            &mut proceed,
            &NoProgress,
        )
        .unwrap();
    // ADR 0057: the failed path's stored observation goes, so the next run
    // reads it instead of trusting a stat the failure contradicted.
    assert_eq!(forgotten, [(Side::Right, path(b"a"))]);
    let RunOutcome::Ran(report) = outcome else {
        panic!("expected a run");
    };
    assert_eq!(report.failures().len(), 1, "{:?}", report.failures());
    assert_eq!(report.failures()[0].path(), Some(&path(b"a")));
    // The three sibling folders and their files copy; `a/x` waits.
    assert_eq!(report.copied(), 6, "{:?}", report.failures());
    assert!(!right.join("a/x").exists());
    for (folder, file) in [("a-b", "y"), ("a.txt", "z"), ("a0", "w")] {
        assert_eq!(
            fs::read(right.join(folder).join(file)).unwrap(),
            b"keep",
            "{folder}/{file}"
        );
    }
}

#[test]
fn an_immediate_stop_leaves_leftovers_for_the_next_run() {
    let mut pair = fixture(SyncMode::Sync);
    let leftover = pair.left.path().join(".foldover-tmp-interrupted");
    fs::write(&leftover, b"unfinished").unwrap();
    let prepared = pair.prepare();
    let mut store = pair.store();
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |revision, commit| store.apply(revision, commit),
            &mut || ScanControl::Cancel,
            &NoProgress,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("a stopped run reports itself, not an approval request")
    };

    assert_eq!(report.completion(), Completion::Cancelled);
    assert_eq!(report.recovered(), 0);
    assert!(report.failures().is_empty());
    assert_eq!(fs::read(leftover).unwrap(), b"unfinished");
    assert!(!pair.left.path().join(".foldover/archive").exists());
}

#[test]
fn a_replaced_folder_at_the_same_path_stops_before_any_change() {
    let mut pair = fixture(SyncMode::Sync);
    for index in 0..3 {
        fs::write(pair.left.path().join(format!("{index}")), b"x").unwrap();
    }
    pair.sync();
    assert!(pair.identities.side(Side::Left).is_some());
    assert!(pair.identities.side(Side::Right).is_some());

    // An unmounted disk can leave an empty folder at the same path.
    let original = pair.right.path().with_extension("original");
    fs::rename(pair.right.path(), &original).unwrap();
    fs::create_dir(pair.right.path()).unwrap();
    assert!(matches!(
        pair.try_prepare(),
        Err(RunError::IdentityChanged { side: Side::Right })
    ));
    assert_eq!(fs::read_dir(pair.left.path()).unwrap().count(), 4);

    fs::remove_dir(pair.right.path()).unwrap();
    fs::rename(&original, pair.right.path()).unwrap();
    assert!(pair.prepare().preview().items().is_empty());
}

#[test]
fn completed_runs_name_their_archive_and_prune_expired_runs() {
    let pair = fixture(SyncMode::Mirror { source: Side::Left });
    fs::write(pair.left.path().join("file"), b"x").unwrap();

    // A run 31 days after an archived one deletes it; a newer one stays.
    let day = std::time::Duration::from_secs(86_400);
    let archive = pair.right.path().join(".foldover/archive");
    for age in [31, 29] {
        let name = foldover_endpoint::archive_name(std::time::UNIX_EPOCH + day * (40 - age));
        fs::create_dir_all(archive.join(&name)).unwrap();
        fs::write(archive.join(name).join("kept"), b"k").unwrap();
    }
    let prepared = pair.prepare();
    let started = std::time::UNIX_EPOCH + day * 40;
    let RunOutcome::Ran(report) = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            started,
            &mut |_, _| Ok(()),
            &mut proceed,
            &NoProgress,
        )
        .unwrap()
    else {
        panic!("expected a run");
    };
    let archive_prefix = format!("{}_", foldover_endpoint::run_name(started, fixture_pair()));
    assert!(report.archive().starts_with(&archive_prefix));
    assert_eq!(report.archive().len(), archive_prefix.len() + 32);
    assert_eq!(report.pruned(), 1);
    assert!(
        !archive
            .join(foldover_endpoint::archive_name(
                std::time::UNIX_EPOCH + day * 9
            ))
            .exists()
    );
    assert!(
        archive
            .join(foldover_endpoint::archive_name(
                std::time::UNIX_EPOCH + day * 11
            ))
            .exists()
    );
}

#[test]
fn no_write_runs_keep_the_journal_while_archives_expire_after_thirty_days() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("edit.txt"), b"original").unwrap();
    pair.sync();
    fs::write(left.join("edit.txt"), b"changed").unwrap();
    let written_at = at(1);
    let written = pair.ran(Approval::default(), written_at);
    let archived = right
        .join(".foldover/archive")
        .join(written.archive())
        .join("edit.txt");

    let boundary = written_at + ARCHIVE_RETENTION;
    pair.ran(Approval::default(), boundary);
    assert_eq!(fs::read(&archived).unwrap(), b"original");
    assert_eq!(
        pair.journal.as_ref().unwrap().runs[0].run,
        written.archive()
    );

    let expired = boundary + Duration::from_secs(1);
    let no_write = pair.ran(Approval::default(), expired);
    assert_eq!(no_write.copied(), 0);
    assert_eq!(no_write.pruned(), 1);
    assert!(!archived.exists());
    let undo = pair.undo_at(expired + HOUR);
    assert_eq!(undo.restored(), 0);
    assert_eq!(
        undo.not_undone()[0].message(),
        "The earlier version is no longer in the archive"
    );
    assert_eq!(fs::read(right.join("edit.txt")).unwrap(), b"changed");
}

#[test]
fn a_stop_after_the_sync_commit_skips_retention_but_the_run_stays_finished() {
    let mut pair = fixture(SyncMode::Sync);
    pair.sync();
    let expired = pair
        .left
        .path()
        .join(".foldover/archive/1970-01-01T00-00-00.000Z");
    fs::create_dir_all(&expired).unwrap();
    fs::write(expired.join("kept"), b"keep me").unwrap();

    let prepared = pair.prepare();
    let stop = std::cell::Cell::new(false);
    let mut store = pair.store();
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Interactive,
            STARTED + ARCHIVE_RETENTION + Duration::from_secs(1),
            &mut |revision, commit| {
                let synced = matches!(commit, Commit::Base { .. });
                store.apply(revision, commit)?;
                if synced {
                    stop.set(true);
                }
                Ok(())
            },
            &mut || match stop.get() {
                true => ScanControl::Cancel,
                false => ScanControl::Continue,
            },
            &NoProgress,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("a completed sync reports itself")
    };

    assert_eq!(report.completion(), Completion::Finished);
    assert_eq!(report.pruned(), 0);
    assert_eq!(fs::read(expired.join("kept")).unwrap(), b"keep me");
}

#[test]
fn persistent_scan_errors_do_not_freeze_archive_retention() {
    let mut pair = fixture(SyncMode::Mirror { source: Side::Left });
    let day = Duration::from_secs(SECONDS_PER_DAY);
    fs::write(pair.left.path().join("file"), b"v1").unwrap();
    pair.sync();
    fs::write(pair.left.path().join("._unclassified"), b"metadata").unwrap();
    let archive = pair.right.path().join(".foldover/archive");

    for days in [40, 80] {
        let expired = archive.join(foldover_endpoint::archive_name(STARTED + day * (days - 31)));
        fs::create_dir_all(&expired).unwrap();
        fs::write(expired.join("old"), b"expired").unwrap();
        fs::write(pair.left.path().join("file"), days.to_string()).unwrap();
        let RunOutcome::Ran(report) = pair.run_at(
            Approval::default(),
            RunContext::Interactive,
            STARTED + day * days,
        ) else {
            panic!("expected a run");
        };
        assert_eq!(report.failures().len(), 1);
        assert_eq!(report.copied(), 1);
        assert!(report.pruned() > 0);
        assert!(!expired.exists());
        assert!(archive.join(report.archive()).join("file").exists());
    }
}

#[test]
fn resolved_conflicts_keep_the_chosen_side_until_either_side_changes() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("file"), b"base").unwrap();
    fs::write(pair.left.path().join("gone"), b"base").unwrap();
    pair.sync();
    fs::write(pair.left.path().join("file"), b"left").unwrap();
    fs::write(pair.right.path().join("file"), b"right").unwrap();
    fs::remove_file(pair.left.path().join("gone")).unwrap();
    fs::write(pair.right.path().join("gone"), b"edited").unwrap();

    let preview = pair.prepare().preview();
    let versions = |name: &[u8]| {
        preview
            .items()
            .iter()
            .find(|item| item.path() == &path(name))
            .unwrap()
            .versions()
    };
    let (left, right) = versions(b"file");
    pair.resolutions.insert(
        path(b"file"),
        foldover_types::Resolution::new(Side::Right, left, right),
    );
    let (left, right) = versions(b"gone");
    pair.resolutions.insert(
        path(b"gone"),
        foldover_types::Resolution::new(Side::Left, left, right),
    );

    let report = pair.sync();
    assert!(report.conflicts().is_empty(), "{:?}", report.conflicts());
    assert_eq!((report.copied(), report.archived()), (1, 1));
    assert_eq!(fs::read(pair.left.path().join("file")).unwrap(), b"right");
    let archive = pair
        .left
        .path()
        .join(".foldover/archive")
        .join(report.archive());
    assert_eq!(fs::read(archive.join("file")).unwrap(), b"left");
    assert!(!pair.right.path().join("gone").exists());

    // A choice made for other versions no longer applies.
    fs::write(pair.left.path().join("file"), b"left again").unwrap();
    fs::write(pair.right.path().join("file"), b"right again").unwrap();
    let report = pair.sync();
    assert_eq!(
        report.conflicts(),
        [(path(b"file"), ConflictKind::BothChanged)]
    );
}

/// A folder deleted on one side while a file inside it changed on the
/// other is one conflict at the folder; choosing a side settles the folder
/// and everything in it.
#[test]
fn a_folder_choice_settles_the_whole_folder() {
    for keep in [Side::Left, Side::Right] {
        let mut pair = fixture(SyncMode::Sync);
        fs::create_dir(pair.left.path().join("photos")).unwrap();
        fs::write(pair.left.path().join("photos/a.jpg"), b"a").unwrap();
        fs::write(pair.left.path().join("photos/b.jpg"), b"b").unwrap();
        pair.sync();
        fs::write(pair.left.path().join("photos/a.jpg"), b"edited").unwrap();
        fs::remove_dir_all(pair.right.path().join("photos")).unwrap();

        let preview = pair.prepare().preview();
        let folder = preview
            .items()
            .iter()
            .find(|item| item.path() == &path(b"photos"))
            .unwrap();
        assert_eq!(
            folder.action(),
            Action::Conflict(ConflictKind::DeletedVersusEdited)
        );
        let (left, right) = folder.versions();
        pair.resolutions.insert(
            path(b"photos"),
            foldover_types::Resolution::new(keep, left, right),
        );

        // Keeping B's deletion empties folder A, so the choice runs as the
        // reviewed preview a person accepts after choosing (§3.6).
        let RunOutcome::Ran(report) = pair.run(Approval::new(3, 0), RunContext::Reviewed) else {
            panic!("a reviewed choice runs");
        };
        assert!(report.conflicts().is_empty(), "{:?}", report.conflicts());
        assert!(report.failures().is_empty(), "{:?}", report.failures());
        match keep {
            Side::Left => {
                let photos = pair.right.path().join("photos");
                assert_eq!(fs::read(photos.join("a.jpg")).unwrap(), b"edited");
                assert_eq!(fs::read(photos.join("b.jpg")).unwrap(), b"b");
            }
            Side::Right => {
                assert!(!pair.left.path().join("photos").exists());
                let archive = pair
                    .left
                    .path()
                    .join(".foldover/archive")
                    .join(report.archive())
                    .join("photos");
                assert_eq!(fs::read(archive.join("a.jpg")).unwrap(), b"edited");
                assert_eq!(fs::read(archive.join("b.jpg")).unwrap(), b"b");
            }
        }
        assert!(pair.prepare().preview().items().is_empty());
    }
}

#[test]
fn earlier_snapshots_supply_versions_for_settled_unchanged_entries() {
    let pair = fixture(SyncMode::Sync);
    let file = pair.left.path().join("file");
    fs::write(&file, b"data").unwrap();
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let first = pair.prepare();

    // A deliberately wrong stored version shows whether it was reused.
    let stored = foldover_types::EntryVersion::new(
        foldover_types::EntryContent::File(foldover_types::Digest::from_bytes([7; 32])),
        foldover_types::Digest::from_bytes([7; 32]),
    );
    let left: BTreeMap<_, _> = first
        .snapshot(Side::Left)
        .into_iter()
        .map(|entry| {
            let observed =
                foldover_endpoint::ObservedEntry::restore(stored, &entry.fingerprint).unwrap();
            (entry.path, observed)
        })
        .collect();
    let draft = PairDraft::new(
        "pair".into(),
        root(pair.left.path()),
        root(pair.right.path()),
        pair.mode,
    )
    .unwrap();
    let config =
        PairConfig::from_stored(PairId::from_bytes([1; 16]).unwrap(), pair.revision, draft)
            .unwrap();
    let inputs = RunInputs::new(config, BTreeMap::new(), pair.identities, BTreeMap::new())
        .with_snapshots(left, BTreeMap::new());
    let second = PairRun::prepare(inputs, &mut proceed, &NoProgress).unwrap();
    assert!(!second.snapshot_changed(Side::Left));
    assert!(!second.snapshot_changed(Side::Right));
    let preview = second.preview();
    assert_eq!(preview.items()[0].versions().0, Some(stored));
}

#[test]
fn preparation_timings_stay_on_the_run_thread() {
    struct Timings {
        thread: std::thread::ThreadId,
        phases: RefCell<Vec<RunPhase>>,
    }
    impl RunProgress for Timings {
        fn measured(&self, phase: RunPhase, _elapsed: Duration) {
            assert_eq!(std::thread::current().id(), self.thread);
            self.phases.borrow_mut().push(phase);
        }
        fn observed(&self, _side: Side, _step: ObserveStep) {}
        fn planned(&self, _changes: u64, _bytes: u64) {}
        fn applied(&self, _bytes: u64) {}
        fn waiting(&self, _holder: Option<&str>) {}
    }
    let pair = fixture(SyncMode::Sync);
    let timings = Timings {
        thread: std::thread::current().id(),
        phases: RefCell::new(Vec::new()),
    };
    PairRun::prepare(pair.inputs(), &mut proceed, &timings).unwrap();
    assert_eq!(
        *timings.phases.borrow(),
        [
            RunPhase::OpenEndpoints,
            RunPhase::Readiness,
            RunPhase::ObserveLeft,
            RunPhase::ObserveRight,
            RunPhase::AlignAndFilter,
            RunPhase::Plan
        ]
    );
}

#[test]
fn filters_from_the_pair_and_both_ignore_files_exclude_entries_on_both_sides() {
    let mut pair = fixture(SyncMode::Sync);
    pair.filters = vec!["*.tmp".into()];
    fs::write(pair.left.path().join("a.tmp"), b"tmp").unwrap();
    fs::write(pair.left.path().join("keep"), b"k").unwrap();
    fs::create_dir(pair.right.path().join("cache")).unwrap();
    fs::write(pair.right.path().join("cache/blob"), b"b").unwrap();
    // Only the right root names the cache; both sides honor it.
    fs::write(pair.right.path().join(".foldoverignore"), b"cache/\n").unwrap();
    pair.sync();
    assert!(!pair.right.path().join("a.tmp").exists());
    assert!(pair.right.path().join("keep").exists());
    assert!(!pair.left.path().join("cache").exists());
    assert!(pair.left.path().join(".foldoverignore").exists());

    // Excluding an already synced file forgets it instead of deleting it.
    fs::write(pair.left.path().join(".foldoverignore"), b"cache/\nkeep\n").unwrap();
    pair.sync();
    fs::remove_file(pair.left.path().join("keep")).unwrap();
    let report = pair.sync();
    assert_eq!(report.archived(), 0);
    assert!(pair.right.path().join("keep").exists());
}

#[test]
fn runs_count_the_bytes_each_side_receives_and_check_free_space() {
    let pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("big"), vec![1; 4096]).unwrap();
    fs::write(pair.right.path().join("small"), vec![2; 100]).unwrap();
    fs::create_dir(pair.right.path().join("folder")).unwrap();
    let run = pair.prepare();
    assert_eq!(run.bytes_to_copy(Side::Right), 4096);
    assert_eq!(run.bytes_to_copy(Side::Left), 100);
    // A temporary volume has room for this.
    assert!(
        pair.prepare()
            .endpoints
            .endpoint(Side::Left)
            .available_space()
            .unwrap()
            > 0
    );
}

#[test]
fn copies_need_their_size_plus_the_reserve() {
    let reserve = super::SPACE_RESERVE;
    assert!(super::require_space(Side::Left, 10, 10 + reserve).is_ok());
    assert!(matches!(
        super::require_space(Side::Right, 11, 10 + reserve),
        Err(RunError::InsufficientSpace {
            side: Side::Right,
            needed: 11,
            ..
        })
    ));
    assert!(super::require_space(Side::Left, u64::MAX, u64::MAX).is_err());
}

#[test]
fn files_too_large_in_either_folder_are_skipped_in_both() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("small"), b"a").unwrap();
    fs::write(pair.left.path().join("big"), b"0123456789").unwrap();
    pair.sync();

    pair.size_limit = Some(5);
    assert!(pair.prepare().preview().items().is_empty());

    // Shrinking it on one side changes nothing while the other is too large.
    fs::write(pair.left.path().join("big"), b"xyz").unwrap();
    fs::write(pair.left.path().join("small"), b"b").unwrap();
    let report = pair.sync();
    assert_eq!((report.copied(), report.archived()), (1, 0));
    assert_eq!(
        fs::read(pair.right.path().join("big")).unwrap(),
        b"0123456789"
    );
    assert_eq!(fs::read(pair.left.path().join("big")).unwrap(), b"xyz");
    assert_eq!(fs::read(pair.right.path().join("small")).unwrap(), b"b");

    // The base row survived the skip, so the edit made meanwhile syncs.
    pair.size_limit = None;
    let preview = pair.prepare().preview();
    assert_eq!(
        preview
            .items()
            .iter()
            .map(|item| (item.path().clone(), item.action()))
            .collect::<Vec<_>>(),
        [(
            path(b"big"),
            Action::Copy {
                to: Side::Right,
                change: ChangeKind::ReplaceContent
            }
        )]
    );
}

#[test]
fn files_old_in_both_folders_are_skipped_until_edited() {
    let mut pair = fixture(SyncMode::Sync);
    let age = |name: &str, folder: &Path| {
        let file = fs::File::options()
            .write(true)
            .open(folder.join(name))
            .unwrap();
        let hundred_days = std::time::Duration::from_secs(100 * 24 * 60 * 60);
        file.set_modified(std::time::SystemTime::now() - hundred_days)
            .unwrap();
    };
    // Synced long ago: the copy carries the old modification time.
    fs::write(pair.left.path().join("kept"), b"k").unwrap();
    age("kept", pair.left.path());
    pair.sync();
    fs::write(pair.left.path().join("stale"), b"s").unwrap();
    age("stale", pair.left.path());
    fs::write(pair.left.path().join("fresh"), b"f").unwrap();

    pair.age_limit = Some(30);
    let report = pair.sync();
    assert_eq!(report.copied(), 1);
    assert!(pair.right.path().join("fresh").exists());
    assert!(!pair.right.path().join("stale").exists());

    // An edit makes it recent on one side: it syncs as an edit.
    fs::write(pair.left.path().join("kept"), b"edited").unwrap();
    let report = pair.sync();
    assert_eq!((report.copied(), report.conflicts().len()), (1, 0));
    assert_eq!(fs::read(pair.right.path().join("kept")).unwrap(), b"edited");
}

#[test]
fn age_excluded_files_stay_in_the_snapshot_cache_for_reuse() {
    let mut pair = fixture(SyncMode::Sync);
    let file = pair.left.path().join("old");
    fs::write(&file, b"data").unwrap();
    let hundred_days = std::time::Duration::from_secs(100 * 24 * 60 * 60);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - hundred_days)
        .unwrap();
    pair.age_limit = Some(30);

    // Old on the only side that has it: skipped in both, so not planned.
    let first = pair.prepare();
    assert!(first.preview().items().is_empty());
    // The observation still feeds the next run's cache.
    let cached = first
        .snapshot(Side::Left)
        .into_iter()
        .find(|entry| entry.path == path(b"old"))
        .expect("an age-excluded file stays cached");

    // A wrong stored version proves the next run reused it without rereading.
    let stored = foldover_types::EntryVersion::new(
        foldover_types::EntryContent::File(foldover_types::Digest::from_bytes([7; 32])),
        foldover_types::Digest::from_bytes([7; 32]),
    );
    let left: BTreeMap<_, _> = [(
        cached.path.clone(),
        foldover_endpoint::ObservedEntry::restore(stored, &cached.fingerprint).unwrap(),
    )]
    .into_iter()
    .collect();
    let inputs = pair.inputs().with_snapshots(left, BTreeMap::new());
    let second = PairRun::prepare(inputs, &mut proceed, &NoProgress).unwrap();
    assert!(!second.snapshot_changed(Side::Left));
    assert!(!second.snapshot_changed(Side::Right));
    assert!(second.preview().items().is_empty());
    assert_eq!(
        second
            .snapshot(Side::Left)
            .iter()
            .find(|entry| entry.path == path(b"old"))
            .map(|entry| entry.version),
        Some(stored)
    );
}

#[test]
fn snapshot_changes_include_edits_additions_and_removals() {
    let pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("a"), b"first").unwrap();
    let first = pair.prepare();
    assert!(first.snapshot_changed(Side::Left));
    let previous: BTreeMap<_, _> = first
        .snapshot(Side::Left)
        .into_iter()
        .map(|entry| {
            (
                entry.path,
                ObservedEntry::restore(entry.version, &entry.fingerprint).unwrap(),
            )
        })
        .collect();
    fs::write(pair.left.path().join("a"), b"edited with another size").unwrap();
    fs::write(pair.left.path().join("a-b"), b"added").unwrap();
    let edited = PairRun::prepare(
        pair.inputs().with_snapshots(previous, BTreeMap::new()),
        &mut proceed,
        &NoProgress,
    )
    .unwrap();
    assert!(edited.snapshot_changed(Side::Left));
    assert!(!edited.snapshot_changed(Side::Right));
    let previous: BTreeMap<_, _> = edited
        .snapshot(Side::Left)
        .into_iter()
        .map(|entry| {
            (
                entry.path,
                ObservedEntry::restore(entry.version, &entry.fingerprint).unwrap(),
            )
        })
        .collect();
    fs::remove_file(pair.left.path().join("a")).unwrap();
    let removed = PairRun::prepare(
        pair.inputs().with_snapshots(previous, BTreeMap::new()),
        &mut proceed,
        &NoProgress,
    )
    .unwrap();
    assert!(removed.snapshot_changed(Side::Left));
    assert!(!removed.snapshot_changed(Side::Right));
    assert_eq!(
        removed
            .snapshot(Side::Left)
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>(),
        [path(b"a-b")]
    );
}

const MIB: usize = 1024 * 1024;

/// Content big enough to resume.
fn resumable_content() -> Vec<u8> {
    (0..RESUMABLE_BYTES)
        .map(|index| (index % 253) as u8)
        .collect()
}

const RESUMABLE_BYTES: usize = 40 * MIB;
/// The least a broken-off copy keeps (the driver's `PARTIAL_MIN_BYTES`).
const PARTIAL_MIN_BYTES: u64 = 16 * MIB as u64;
/// Paces `resumable_content` to 2.5 s. Copies on workers ask the control
/// only every 100 ms, not once per read as on the run's thread; paced,
/// a copy moves 1.6 MiB between two asks, never the whole rest.
const RESUMABLE_PACE: u64 = 16 * MIB as u64;
/// Where a test breaks the copy off: past the 16 MiB a kept partial
/// needs, well before the end.
const BREAK_OFF_AT: u64 = 20 * MIB as u64;

/// Bytes a copy into `folder` staged so far.
fn staged_bytes(folder: &Path) -> u64 {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".foldover-tmp-")
        })
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
}

/// Cancelling the last in-flight copy must not become a failed, finished
/// run just because there is no next row at which to notice the stop.
#[test]
fn an_inflight_copy_cancels_without_becoming_a_failure() {
    for (left_kind, right_kind) in [
        (RightKind::Local, RightKind::Local),
        (RightKind::Local, RightKind::Sftp),
        (RightKind::Sftp, RightKind::Sftp),
    ] {
        if (left_kind == RightKind::Sftp || right_kind == RightKind::Sftp)
            && sftp_server().is_none()
        {
            eprintln!("sftp-server not found; skipping streamed cancellation cases");
            continue;
        }
        let mut pair = fixture(SyncMode::Sync);
        pair.bandwidth_limit = Some(MIB as u64);
        let data = vec![37; 4 * MIB];
        fs::write(pair.left.path().join("big.bin"), &data).unwrap();
        let endpoint = |folder: &Path, kind| {
            if kind == RightKind::Sftp {
                foldover_endpoint::Endpoint::Sftp(
                    foldover_endpoint::SftpEndpoint::spawn(
                        &sftp_server().unwrap(),
                        &[std::ffi::OsStr::new("-d"), std::ffi::OsStr::new("/")],
                        folder.as_os_str().as_bytes(),
                    )
                    .unwrap(),
                )
            } else {
                foldover_endpoint::Endpoint::Local(
                    foldover_endpoint::LocalEndpoint::open(folder).unwrap(),
                )
            }
        };
        let endpoints = foldover_endpoint::EndpointPair::new(
            endpoint(pair.left.path(), left_kind),
            endpoint(pair.right.path(), right_kind),
        );
        let prepared =
            PairRun::prepare_on(pair.inputs(), endpoints, &mut proceed, &NoProgress).unwrap();
        let right = pair.right.path().to_owned();
        let mut store = pair.store();
        let cancelled = std::cell::Cell::new(false);
        let outcome = prepared
            .execute(
                Approval::default(),
                RunContext::Reviewed,
                STARTED,
                &mut |revision, commit| store.apply(revision, commit),
                &mut || match staged_bytes(&right) >= MIB as u64 / 4 {
                    true => {
                        cancelled.set(true);
                        ScanControl::Cancel
                    }
                    false => ScanControl::Continue,
                },
                &NoProgress,
            )
            .unwrap();
        assert!(cancelled.get(), "the control must cancel an in-flight copy");
        let RunOutcome::Ran(report) = outcome else {
            panic!("expected a cancelled run");
        };
        assert_eq!(
            report.completion(),
            Completion::Cancelled,
            "{:?}; copied {}",
            report.failures(),
            report.copied()
        );
        assert!(report.failures().is_empty(), "{:?}", report.failures());
        assert_eq!(report.copied(), 0);
        assert!(!right.join("big.bin").exists());
        assert!(pair.base.is_empty());
        assert!(pair.identities.side(Side::Right).is_none());
        pair.bandwidth_limit = None;
        pair.right_kind = right_kind;
        let report = pair.sync();
        assert_eq!(report.completion(), Completion::Finished);
        assert!(report.failures().is_empty(), "{:?}", report.failures());
        assert_eq!(fs::read(right.join("big.bin")).unwrap(), data);
    }
}

#[test]
fn cancelling_a_copy_preserves_another_entries_failure() {
    let mut pair = fixture(SyncMode::Sync);
    pair.bandwidth_limit = Some(MIB as u64);
    fs::write(pair.left.path().join("a"), b"planned").unwrap();
    fs::write(pair.left.path().join("b"), vec![37; 4 * MIB]).unwrap();
    let prepared = pair.prepare();
    let right = pair.right.path().to_owned();
    // This copy must fail, independently of the later stop of `b`.
    fs::write(right.join("a"), b"unreviewed change").unwrap();
    let mut store = pair.store();
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |revision, commit| store.apply(revision, commit),
            &mut || match staged_bytes(&right) >= MIB as u64 / 4 {
                true => ScanControl::Cancel,
                false => ScanControl::Continue,
            },
            &NoProgress,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("expected a cancelled run");
    };
    assert_eq!(report.completion(), Completion::Cancelled);
    assert_eq!(report.failures().len(), 1, "{:?}", report.failures());
    assert_eq!(report.failures()[0].path(), Some(&path(b"a")));
    assert_eq!(fs::read(right.join("a")).unwrap(), b"unreviewed change");
    assert!(!right.join("b").exists());
    assert!(pair.base.is_empty());
    assert!(pair.identities.side(Side::Right).is_none());
}

/// Run a paced copy into the left folder, cancel it once `BREAK_OFF_AT`
/// arrived, then lift the pace; returns the partial it kept.
fn break_off(pair: &mut Fixture) -> std::path::PathBuf {
    pair.bandwidth_limit = Some(RESUMABLE_PACE);
    let prepared = pair.prepare();
    pair.bandwidth_limit = None;
    let left = pair.left.path().to_owned();
    let mut store = pair.store();
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            at(1),
            &mut |planned, commit| store.apply(planned, commit),
            &mut || match staged_bytes(&left) >= BREAK_OFF_AT {
                true => ScanControl::Cancel,
                false => ScanControl::Continue,
            },
            &NoProgress,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("unexpected approval request");
    };
    assert_eq!(report.copied(), 0);
    assert_eq!(report.completion(), Completion::Cancelled);
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    let mut kept = fs::read_dir(pair.left.path().join(".foldover/partial"))
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let partial = kept.next().expect("a kept partial");
    assert!(kept.next().is_none());
    partial
}

/// PLAN.md §4.9: copies to and from a server run on several sessions at
/// once, each file whole and recorded once.
#[test]
fn many_files_reach_a_server_and_come_back_on_several_sessions() {
    const FOLDERS: usize = 3;
    const FILES: usize = 20;
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    let file = |folder: usize, file: usize| format!("folder {folder}/file {file}.txt");
    for folder in 0..FOLDERS {
        fs::create_dir(left.join(format!("folder {folder}"))).unwrap();
        for index in 0..FILES {
            fs::write(
                left.join(file(folder, index)),
                file(folder, index).repeat(500),
            )
            .unwrap();
        }
    }

    let report = pair.sync();
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!(report.copied(), (FOLDERS + FOLDERS * FILES) as u64);
    for folder in 0..FOLDERS {
        for index in 0..FILES {
            let path = file(folder, index);
            assert_eq!(
                fs::read(right.join(&path)).unwrap(),
                fs::read(left.join(&path)).unwrap()
            );
        }
    }
    assert!(pair.prepare().preview().items().is_empty());

    // Back from the server: it is the source now.
    for index in 0..FILES {
        fs::write(right.join(file(0, index)), format!("edited {index}")).unwrap();
    }
    let report = pair.sync();
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!(report.copied(), FILES as u64);
    for index in 0..FILES {
        assert_eq!(
            fs::read_to_string(left.join(file(0, index))).unwrap(),
            format!("edited {index}")
        );
    }
    assert!(pair.prepare().preview().items().is_empty());
}

/// PLAN.md §4.9: a pair's bandwidth limit paces its copies, local and
/// streamed alike, across all of a run's files.
#[test]
fn a_bandwidth_limit_paces_copies() {
    const LIMIT: u64 = 1_000_000;
    const FILE_BYTES: usize = 2_000_000;
    // Two files' data at the limit takes 4 s, well beyond a run's own
    // cost; allow for clock grain.
    const AT_LEAST: Duration = Duration::from_millis(3_950);
    for kind in [RightKind::Local, RightKind::Sftp] {
        if kind == RightKind::Sftp && sftp_server().is_none() {
            eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
            continue;
        }
        let mut pair = fixture(SyncMode::Sync);
        pair.right_kind = kind;
        pair.bandwidth_limit = Some(LIMIT);
        for name in ["a.bin", "b.bin"] {
            fs::write(pair.left.path().join(name), vec![7; FILE_BYTES]).unwrap();
        }

        let started = std::time::Instant::now();
        let report = pair.sync();
        assert_eq!(report.copied(), 2, "{:?}", report.failures());
        assert!(started.elapsed() >= AT_LEAST, "{:?}", started.elapsed());
        assert_eq!(
            fs::read(pair.right.path().join("b.bin")).unwrap().len(),
            FILE_BYTES
        );
    }
}

/// PLAN.md §4.9: a large copy that breaks off keeps what arrived, and the
/// next run fetches only the rest.
#[test]
fn a_broken_off_copy_from_a_server_resumes_where_it_stopped() {
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    let data = resumable_content();
    fs::write(right.join("big.bin"), &data).unwrap();

    let partial = break_off(&mut pair);
    let kept = fs::metadata(&partial).unwrap().len();
    assert!(
        (PARTIAL_MIN_BYTES..RESUMABLE_BYTES as u64).contains(&kept),
        "{kept}"
    );
    assert!(!left.join("big.bin").exists());

    let report = pair.sync();
    assert_eq!(report.copied(), 1, "{:?}", report.failures());
    assert!(fs::read(left.join("big.bin")).unwrap() == data);
    assert!(!partial.exists());
}

/// PLAN.md §4.10: a decomposed name reaches an SFTP server composed; the
/// next run finds nothing to do, and an edit there comes back to the
/// spelling the pair knows.
#[test]
fn decomposed_names_reach_a_server_composed_and_stay_in_sync() {
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    let (decomposed, composed) = ("cafe\u{301}", "caf\u{e9}");
    fs::create_dir(left.join(decomposed)).unwrap();
    fs::write(left.join(decomposed).join("menu.txt"), b"soup").unwrap();

    let report = pair.sync();
    assert_eq!(report.copied(), 2, "{:?}", report.failures());
    let names = |folder: &Path| -> Vec<std::ffi::OsString> {
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name != ".foldover")
            .collect()
    };
    assert_eq!(names(&right), [composed]);
    assert!(pair.prepare().preview().items().is_empty());

    fs::write(right.join(composed).join("menu.txt"), b"soup and bread").unwrap();
    let report = pair.sync();
    assert_eq!(report.copied(), 1, "{:?}", report.failures());
    assert_eq!(names(&left), [decomposed]);
    assert_eq!(
        fs::read(left.join(decomposed).join("menu.txt")).unwrap(),
        b"soup and bread"
    );
    assert_eq!(names(&right), [composed]);
    assert!(pair.prepare().preview().items().is_empty());
}

/// A kept part that no longer matches fails its copy once, then the copy
/// starts over.
#[test]
fn a_corrupt_partial_is_dropped_and_the_copy_starts_over() {
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    let data = resumable_content();
    fs::write(right.join("big.bin"), &data).unwrap();
    let partial = break_off(&mut pair);
    let mut garbled = fs::read(&partial).unwrap();
    garbled[MIB] ^= 0xff;
    fs::write(&partial, garbled).unwrap();

    let report = pair.sync();
    assert_eq!(report.copied(), 0);
    assert_eq!(report.failures().len(), 1, "{:?}", report.failures());
    assert!(!partial.exists());
    assert!(!left.join("big.bin").exists());

    let report = pair.sync();
    assert_eq!(report.copied(), 1, "{:?}", report.failures());
    assert!(fs::read(left.join("big.bin")).unwrap() == data);
}

/// Review of #83: a large copy that arrived whole but could not be
/// placed, because the file it replaces changed meanwhile, threw its data
/// away; the next attempt fetched it all again.
#[test]
fn a_whole_copy_that_cannot_be_placed_keeps_its_data() {
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("big.bin"), b"old").unwrap();
    pair.sync();
    let data = resumable_content();
    fs::write(right.join("big.bin"), &data).unwrap();

    // Partway through the paced copy, someone edits the file it replaces.
    pair.bandwidth_limit = Some(RESUMABLE_PACE);
    let prepared = pair.prepare();
    let mut store = pair.store();
    let mut edited = false;
    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Interactive,
            at(1),
            &mut |planned, commit| store.apply(planned, commit),
            &mut || {
                if !edited && staged_bytes(&left) >= BREAK_OFF_AT {
                    fs::write(left.join("big.bin"), b"edited here").unwrap();
                    edited = true;
                }
                ScanControl::Continue
            },
            &NoProgress,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("unexpected approval request");
    };
    assert!(edited, "the copy ended before the edit");
    assert_eq!(report.copied(), 0);
    assert_eq!(report.failures().len(), 1, "{:?}", report.failures());
    assert_eq!(fs::read(left.join("big.bin")).unwrap(), b"edited here");
    let kept: Vec<u64> = fs::read_dir(left.join(".foldover/partial"))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().metadata().unwrap().len())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(kept, [data.len() as u64]);
}

/// Losing the optional LSTAT after the RENAME acknowledgement must leave
/// both creates and replacements in the undo journal.
#[test]
fn undo_covers_an_acknowledged_sftp_rename_even_when_its_stat_is_lost() {
    use std::ffi::OsStr;

    // Forward each request and answer, then disconnect immediately after
    // placing the file. Leave identity, lease and archive renames alone.
    const PROXY: &str = r#"
import struct, subprocess, sys
server = subprocess.Popen(sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
def forward(source, target):
    head = source.read(4)
    if not head:
        return None
    body = source.read(struct.unpack(">I", head)[0])
    target.write(head + body)
    target.flush()
    return body

while request := forward(sys.stdin.buffer, server.stdin):
    forward(server.stdout, sys.stdout.buffer)
    if request[0] == 18 and request.endswith(b"/name") and b"/.foldover/" not in request:
        break
server.stdin.close()
server.wait()
"#;
    let Some(server) = sftp_server() else {
        return;
    };
    for previous in [None, Some(b"old")] {
        let mut pair = fixture(SyncMode::Sync);
        pair.right_kind = RightKind::Sftp;
        let source = pair.left.path().join("name");
        let target = pair.right.path().join("name");
        if let Some(data) = previous {
            fs::write(&source, data).unwrap();
        }
        assert!(pair.sync().failures().is_empty());
        let before = pair.base.clone();
        fs::write(source, b"new contents").unwrap();
        let right = foldover_endpoint::SftpEndpoint::spawn(
            Path::new("python3"),
            &[
                OsStr::new("-c"),
                OsStr::new(PROXY),
                server.as_os_str(),
                OsStr::new("-d"),
                OsStr::new("/"),
            ],
            pair.right.path().as_os_str().as_bytes(),
        )
        .unwrap();
        let left = foldover_endpoint::LocalEndpoint::open(pair.left.path()).unwrap();
        let endpoints = foldover_endpoint::EndpointPair::new(
            foldover_endpoint::Endpoint::Local(left),
            foldover_endpoint::Endpoint::Sftp(right),
        );
        let prepared =
            PairRun::prepare_on(pair.inputs(), endpoints, &mut proceed, &NoProgress).unwrap();
        let run = observations(prepared, &mut pair, RunContext::Interactive);
        assert_eq!(fs::read(&target).unwrap(), b"new contents");
        assert_eq!(run.report.copied(), 1, "{:?}", run.report.failures());
        assert!(run.forgotten.contains(&(Side::Right, path(b"name"))));
        assert_ne!(pair.base, before);
        let undo = pair.undo_at(at(2));
        assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
        assert_eq!(pair.base, before);
        match previous {
            Some(data) => assert_eq!(fs::read(target).unwrap(), data),
            None => assert!(!target.exists()),
        }
    }
}

#[test]
fn sftp_folders_sync_like_local_ones() {
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    fs::create_dir(pair.left.path().join("docs")).unwrap();
    fs::write(pair.left.path().join("docs/a.txt"), b"a").unwrap();
    fs::write(pair.left.path().join("top"), vec![3; 300_000]).unwrap();
    std::os::unix::fs::symlink("top", pair.left.path().join("link")).unwrap();
    let report = pair.sync();
    assert_eq!(report.copied(), 4, "{:?}", report.failures());
    assert_eq!(
        fs::read(pair.right.path().join("docs/a.txt")).unwrap(),
        b"a"
    );
    assert_eq!(
        fs::read(pair.right.path().join("top")).unwrap(),
        vec![3; 300_000]
    );
    assert!(pair.right.path().join(".foldover/id").exists());
    assert!(pair.prepare().preview().items().is_empty());

    // An edit on the server comes back; a deletion here is archived there.
    fs::write(
        pair.right.path().join("docs/a.txt"),
        b"edited on the server",
    )
    .unwrap();
    fs::remove_file(pair.left.path().join("top")).unwrap();
    let report = pair.sync();
    assert_eq!(
        (report.copied(), report.archived()),
        (1, 1),
        "{:?}",
        report.failures()
    );
    assert_eq!(
        fs::read(pair.left.path().join("docs/a.txt")).unwrap(),
        b"edited on the server"
    );
    assert!(!pair.right.path().join("top").exists());
    let archived = pair
        .right
        .path()
        .join(".foldover/archive")
        .join(report.archive())
        .join("top");
    assert_eq!(fs::read(archived).unwrap(), vec![3; 300_000]);

    // Edits on both sides are a conflict; neither is overwritten.
    fs::write(pair.left.path().join("docs/a.txt"), b"here").unwrap();
    fs::write(pair.right.path().join("docs/a.txt"), b"there").unwrap();
    let report = pair.sync();
    assert_eq!(report.conflicts().len(), 1);
    assert_eq!(
        fs::read(pair.right.path().join("docs/a.txt")).unwrap(),
        b"there"
    );
}

/// Full durability cannot be promised to an SFTP folder; the run must
/// refuse before anything mutates either side, identity files included.
#[test]
fn full_durability_rejects_a_run_with_an_sftp_side() {
    if sftp_server().is_none() {
        eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
        return;
    }
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = RightKind::Sftp;
    pair.durability = foldover_types::Durability::Full;
    fs::write(pair.left.path().join("report"), b"new").unwrap();
    let error = pair
        .prepare()
        .execute(
            Approval::default(),
            RunContext::Interactive,
            STARTED,
            &mut |_, _| panic!("nothing may commit"),
            &mut proceed,
            &NoProgress,
        )
        .unwrap_err();
    assert!(
        matches!(error, RunError::UnsupportedDurability { side: Side::Right }),
        "{error:?}"
    );
    // Nothing was written: no identities, no copy, no archive.
    assert!(!pair.left.path().join(".foldover").exists());
    assert!(!pair.right.path().join(".foldover").exists());
    assert!(!pair.right.path().join("report").exists());
    assert_eq!(fs::read(pair.left.path().join("report")).unwrap(), b"new");
}

#[test]
fn required_review_stops_every_run_even_when_removal_protection_is_disabled() {
    let mut pair = fixture(SyncMode::Sync);
    pair.review_policy = ReviewPolicy::Required;
    pair.removal_protection = RemovalProtection::Disabled;
    fs::write(pair.left.path().join("new"), b"n").unwrap();

    for context in [RunContext::Interactive, RunContext::Unattended] {
        let RunOutcome::NeedsApproval(preview) = pair.run(Approval::default(), context) else {
            panic!("an unreviewed first run must wait");
        };
        assert_eq!(preview.items().len(), 1);
    }
    // Nothing was written: no identities, no copy.
    assert!(pair.identities.side(Side::Left).is_none());
    assert!(!pair.left.path().join(".foldover").exists());
    assert_eq!(fs::read_dir(pair.right.path()).unwrap().count(), 0);

    let RunOutcome::Ran(report) = pair.run(Approval::default(), RunContext::Reviewed) else {
        panic!("a reviewed first run runs");
    };
    assert_eq!(report.copied(), 1);
    assert!(pair.identities.side(Side::Right).is_some());
    fs::write(pair.left.path().join("later"), b"next run").unwrap();
    for context in [RunContext::Interactive, RunContext::Unattended] {
        assert!(matches!(
            pair.run(Approval::default(), context),
            RunOutcome::NeedsApproval(_)
        ));
        assert!(!pair.right.path().join("later").exists());
    }
}

#[test]
fn automatic_first_runs_copy_without_review() {
    for mode in [SyncMode::Sync, SyncMode::Backup { source: Side::Left }] {
        for context in [RunContext::Interactive, RunContext::Unattended] {
            let mut pair = fixture(mode);
            fs::write(pair.left.path().join("new"), b"current content").unwrap();
            let RunOutcome::Ran(report) = pair.run(Approval::default(), context) else {
                panic!("automatic first copy must run without review");
            };
            assert_eq!(report.copied(), 1);
            assert_eq!(
                fs::read(pair.right.path().join("new")).unwrap(),
                b"current content"
            );
        }
    }
}

#[test]
fn disabling_removal_protection_allows_mass_and_sudden_empty_archives() {
    for count in [3, 61] {
        for context in [RunContext::Interactive, RunContext::Unattended] {
            let mut pair = fixture(SyncMode::Sync);
            pair.removal_protection = RemovalProtection::Disabled;
            for index in 0..count {
                fs::write(
                    pair.left.path().join(format!("{index}")),
                    b"kept in archive",
                )
                .unwrap();
            }
            pair.sync();
            for index in 0..count {
                fs::remove_file(pair.right.path().join(format!("{index}"))).unwrap();
            }
            let preview = pair.prepare().preview();
            assert_eq!(
                preview.deletion_review(Side::Left, context),
                DeletionReview::WithinLimits
            );
            let RunOutcome::Ran(report) = pair.run(Approval::default(), context) else {
                panic!("disabled removal protection should allow the fresh plan");
            };
            assert_eq!(report.archived(), count);
            assert_eq!(
                fs::read(
                    pair.left
                        .path()
                        .join(".foldover/archive")
                        .join(report.archive())
                        .join("0")
                )
                .unwrap(),
                b"kept in archive"
            );
        }
    }
}

#[test]
fn a_suddenly_empty_folder_needs_review_before_the_other_side_is_emptied() {
    let mut pair = fixture(SyncMode::Sync);
    for index in 0..3 {
        fs::write(pair.left.path().join(format!("{index}")), b"x").unwrap();
    }
    pair.sync();
    for index in 0..3 {
        fs::remove_file(pair.right.path().join(format!("{index}"))).unwrap();
    }

    // Three deletions are far below the mass-deletion fuse.
    for context in [RunContext::Interactive, RunContext::Unattended] {
        assert!(matches!(
            pair.run(Approval::new(3, 0), context),
            RunOutcome::NeedsApproval(_)
        ));
    }
    assert_eq!(fs::read_dir(pair.left.path()).unwrap().count(), 4);
    let RunOutcome::Ran(report) = pair.run(Approval::new(3, 0), RunContext::Reviewed) else {
        panic!("a reviewed plan runs");
    };
    assert_eq!(report.archived(), 3);

    // An emptied Backup target only receives copies again: no review.
    let mut backup = fixture(SyncMode::Backup { source: Side::Left });
    fs::write(backup.left.path().join("kept"), b"k").unwrap();
    backup.sync();
    fs::remove_file(backup.right.path().join("kept")).unwrap();
    assert_eq!(backup.sync().copied(), 1);
}

/// PLAN.md §3.6: the canary proves the right folders are mounted; a
/// missing or changed one stops the run before anything writes.
#[test]
fn a_missing_or_changed_canary_stops_the_run_before_any_write() {
    let mut pair = fixture(SyncMode::Sync);
    pair.canary = Some(path(b"docs/canary.txt"));
    fs::create_dir(pair.left.path().join("docs")).unwrap();
    fs::write(pair.left.path().join("docs/canary.txt"), b"canary").unwrap();
    fs::write(pair.left.path().join("file"), b"x").unwrap();

    // Missing on the right: nothing is written, even fully reviewed.
    let error = pair
        .prepare()
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |_, _| panic!("nothing may commit"),
            &mut proceed,
            &NoProgress,
        )
        .unwrap_err();
    assert!(
        matches!(
            error,
            RunError::CanaryMissing {
                side: Side::Right,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(fs::read_dir(pair.right.path()).unwrap().count(), 0);
    assert!(!pair.left.path().join(".foldover").exists());

    // Kept unchanged in both folders, it lets the run proceed. The right's
    // copy carries the left's mtime, like a preserved copy would, so the
    // first sync records the canary in the base.
    fs::create_dir(pair.right.path().join("docs")).unwrap();
    fs::write(pair.right.path().join("docs/canary.txt"), b"canary").unwrap();
    let modified = fs::metadata(pair.left.path().join("docs/canary.txt"))
        .unwrap()
        .modified()
        .unwrap();
    fs::File::open(pair.right.path().join("docs/canary.txt"))
        .unwrap()
        .set_modified(modified)
        .unwrap();
    pair.sync();
    assert_eq!(fs::read(pair.right.path().join("file")).unwrap(), b"x");

    // Changed on a side since the base: CanaryChanged, again no writes.
    fs::write(pair.right.path().join("docs/canary.txt"), b"changed").unwrap();
    fs::write(pair.left.path().join("new"), b"n").unwrap();
    let error = pair
        .prepare()
        .execute(
            Approval::default(),
            RunContext::Interactive,
            STARTED,
            &mut |_, _| panic!("nothing may commit"),
            &mut proceed,
            &NoProgress,
        )
        .unwrap_err();
    assert!(
        matches!(
            error,
            RunError::CanaryChanged {
                side: Side::Right,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(!pair.right.path().join("new").exists());
    assert_eq!(
        fs::read(pair.right.path().join("docs/canary.txt")).unwrap(),
        b"changed"
    );
}

#[test]
fn a_root_whose_identity_changes_mid_run_stops_at_the_next_batch() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("first"), b"f").unwrap();
    pair.sync();
    for index in 0..300 {
        fs::write(pair.left.path().join(format!("{index:03}")), b"x").unwrap();
    }

    let prepared = pair.prepare();
    let identity = pair.right.path().join(".foldover/id");
    let other = EndpointId::from_bytes([7; 16]);
    let mut calls = 0;
    let mut control = || {
        calls += 1;
        if calls == 10 {
            fs::write(&identity, format!("{other}\n")).unwrap();
        }
        ScanControl::Continue
    };
    let base = &mut pair.base;
    let error = prepared
        .execute(
            Approval::default(),
            RunContext::Interactive,
            STARTED,
            &mut |_, commit| {
                if let Commit::Base { updates, .. } = commit {
                    for update in updates {
                        if let BaseUpdate::Record(path, entry) = update {
                            base.insert(path.clone(), *entry);
                        }
                    }
                }
                Ok(())
            },
            &mut control,
            &NoProgress,
        )
        .unwrap_err();
    assert!(
        matches!(error, RunError::IdentityChanged { side: Side::Right }),
        "{error:?}"
    );

    // Writes up to the check landed and were recorded; the rest waited.
    let copied = fs::read_dir(pair.right.path()).unwrap().count() - 1;
    assert_eq!(copied, pair.base.len());
    assert_eq!(copied, 1 + COMMIT_BATCH);
}

const HOUR: std::time::Duration = std::time::Duration::from_secs(3_600);

/// Give up on a busy folder at once, but leave claim promotion enough
/// time for ordinary local and SFTP I/O stalls on shared CI hosts. These
/// run fixtures do not test TTL expiry; lease-specific tests do that.
const TEST_LEASES: LeaseTiming = LeaseTiming {
    ttl: std::time::Duration::from_secs(3),
    beat: std::time::Duration::from_millis(50),
    poll: std::time::Duration::from_millis(20),
    wait: std::time::Duration::ZERO,
};

/// PLAN.md §4: while another Mac's run holds a folder's lease, a run
/// writes nothing and says who is syncing.
#[test]
fn a_folder_another_mac_is_syncing_waits_until_its_lease_is_free_or_dead() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("keep.txt"), b"k").unwrap();
    pair.sync();
    fs::write(left.join("new.txt"), b"n").unwrap();
    let lock = right.join(".foldover/lock");
    fs::write(
        &lock,
        "foldover-lease 1\nholder other/run\nlabel Studio\nbeat 1\n",
    )
    .unwrap();

    let prepared = pair.prepare();
    let mut store = pair.store();
    let busy = prepared.execute(
        Approval::default(),
        RunContext::Interactive,
        at(1),
        &mut |planned, commit| store.apply(planned, commit),
        &mut proceed,
        &NoProgress,
    );
    assert!(
        matches!(&busy, Err(RunError::Lease(LeaseError::Busy { label })) if label == "Studio"),
        "{busy:?}"
    );
    assert!(!right.join("new.txt").exists());
    // Released: the run proceeds and leaves no lease behind.
    fs::remove_file(&lock).unwrap();
    pair.ran(Approval::default(), at(2));
    assert_eq!(fs::read(right.join("new.txt")).unwrap(), b"n");
    assert!(!lock.exists());
}

/// A requested stop during lease acquisition leaves data and the other
/// holder's lock unchanged, without erasing an earlier scan failure.
#[test]
fn cancelling_lease_wait_preserves_failures_without_writing() {
    struct Waiting(Cell<bool>);
    impl RunProgress for Waiting {
        fn observed(&self, _: Side, _: ObserveStep) {}
        fn planned(&self, _: u64, _: u64) {}
        fn applied(&self, _: u64) {}
        fn waiting(&self, holder: Option<&str>) {
            if holder.is_some() {
                self.0.set(true);
            }
        }
    }

    for earlier_failure in [None, Some("An earlier scan failure")] {
        let mut pair = fixture(SyncMode::Sync);
        pair.leases.wait = Duration::from_secs(1);
        fs::write(pair.left.path().join("new.txt"), b"new").unwrap();
        let lock = hold_lease(pair.right.path());
        let original_lock = fs::read(&lock).unwrap();
        let mut prepared = pair.prepare();
        if let Some(message) = earlier_failure {
            prepared.failures.push(Failure {
                path: Some(path(b"unreadable")),
                message: message.to_owned(),
            });
        }
        let expected_failures = prepared.failures.clone();
        let progress = Waiting(Cell::new(false));
        let mut commits = 0;
        let outcome = prepared
            .execute(
                Approval::default(),
                RunContext::Reviewed,
                STARTED,
                &mut |_, _| {
                    commits += 1;
                    Ok(())
                },
                &mut || {
                    if progress.0.get() {
                        ScanControl::Cancel
                    } else {
                        ScanControl::Continue
                    }
                },
                &progress,
            )
            .unwrap();
        assert!(progress.0.get(), "The run must observe a held lease first");
        let RunOutcome::Ran(report) = outcome else {
            panic!("Expected a cancelled run");
        };
        assert_eq!(report.completion(), Completion::Cancelled);
        assert_eq!(report.failures(), expected_failures);
        assert_eq!(report.copied(), 0);
        assert_eq!(commits, 0);
        assert!(pair.base.is_empty());
        assert!(pair.identities.side(Side::Left).is_none());
        assert!(pair.identities.side(Side::Right).is_none());
        assert!(!pair.right.path().join("new.txt").exists());
        assert!(!pair.left.path().join(".foldover/lock").exists());
        assert_eq!(fs::read(lock).unwrap(), original_lock);
    }
}

/// Only a lease another run kept is worth trying again later; a run
/// that lost its lease or was stopped needs a person.
#[test]
fn only_a_busy_folder_is_retried_unattended() {
    let busy = RunError::Lease(LeaseError::Busy {
        label: "Studio".into(),
    });
    assert!(busy.folder_busy());
    for error in [
        RunError::Lease(LeaseError::Lost),
        RunError::Lease(LeaseError::Cancelled),
        RunError::Cancelled,
    ] {
        assert!(!error.folder_busy(), "{error:?}");
    }
}

/// A live lease another run holds on `folder`.
fn hold_lease(folder: &std::path::Path) -> std::path::PathBuf {
    let lock = folder.join(".foldover/lock");
    fs::create_dir_all(folder.join(".foldover")).unwrap();
    fs::write(
        &lock,
        "foldover-lease 1\nholder other/run\nlabel Studio\nbeat 1\n",
    )
    .unwrap();
    lock
}

/// ADR 0047: a Backup only reads its source, so it takes no lease there
/// and never waits for another pair or Mac using the same folder. The
/// other run's lease and temporaries stay as they are.
#[test]
fn a_backup_reads_its_source_without_waiting_for_its_lease() {
    for mode in [
        SyncMode::Backup { source: Side::Left },
        SyncMode::Mirror { source: Side::Left },
    ] {
        let mut pair = fixture(mode);
        pair.leases = TEST_LEASES;
        let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
        fs::write(left.join("file"), b"v1").unwrap();
        let lock = hold_lease(&left);
        let report = pair.ran(Approval::default(), at(1));
        assert_eq!(report.copied(), 1);
        assert_eq!(fs::read(right.join("file")).unwrap(), b"v1");
        // The other run still holds the source; this one released the
        // target it wrote.
        assert!(lock.exists());
        assert!(!right.join(".foldover/lock").exists());

        // A two-way pair writes both folders, so it waits for the lease.
        let mut two_way = fixture(SyncMode::Sync);
        two_way.leases = TEST_LEASES;
        fs::write(two_way.left.path().join("file"), b"v1").unwrap();
        hold_lease(two_way.left.path());
        let prepared = two_way.prepare();
        let mut store = two_way.store();
        let busy = prepared.execute(
            Approval::default(),
            RunContext::Interactive,
            at(1),
            &mut |planned, commit| store.apply(planned, commit),
            &mut proceed,
            &NoProgress,
        );
        assert!(
            matches!(&busy, Err(RunError::Lease(LeaseError::Busy { .. }))),
            "{busy:?}"
        );
    }
}

/// A person's choice to copy a change back into a Backup's source, or a
/// temporary an interrupted write left there, makes the run write the
/// source: then it takes the source's lease like any writer.
#[test]
fn a_backup_leases_its_source_when_it_writes_there() {
    let busy = |pair: &mut Fixture| {
        let prepared = pair.prepare();
        let mut store = pair.store();
        prepared.execute(
            Approval::default(),
            RunContext::Interactive,
            at(2),
            &mut |planned, commit| store.apply(planned, commit),
            &mut proceed,
            &NoProgress,
        )
    };

    let mut pair = fixture(SyncMode::Backup { source: Side::Left });
    pair.leases = TEST_LEASES;
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("file"), b"v1").unwrap();
    pair.sync();
    fs::write(right.join("file"), b"edited on the target").unwrap();
    fs::write(left.join("file"), b"v2").unwrap();
    pair.keep(Side::Right, b"file");
    let lock = hold_lease(&left);
    let refused = busy(&mut pair);
    assert!(
        matches!(&refused, Err(RunError::Lease(LeaseError::Busy { .. }))),
        "{refused:?}"
    );
    assert_eq!(fs::read(left.join("file")).unwrap(), b"v2");
    fs::remove_file(&lock).unwrap();
    pair.ran(Approval::default(), at(3));
    assert_eq!(
        fs::read(left.join("file")).unwrap(),
        b"edited on the target"
    );

    let mut pair = fixture(SyncMode::Backup { source: Side::Left });
    pair.leases = TEST_LEASES;
    let left = pair.left.path().to_owned();
    fs::write(left.join(".foldover-tmp-left"), b"interrupted").unwrap();
    let lock = hold_lease(&left);
    assert!(matches!(
        busy(&mut pair),
        Err(RunError::Lease(LeaseError::Busy { .. }))
    ));
    assert!(left.join(".foldover-tmp-left").exists());
    fs::remove_file(&lock).unwrap();
    let report = pair.ran(Approval::default(), at(3));
    assert_eq!(report.recovered(), 1);
    assert!(!left.join(".foldover-tmp-left").exists());
}

/// Runs `hours` after the first, so each gets its own archive folder.
fn at(hours: u32) -> std::time::SystemTime {
    STARTED + HOUR * hours
}

impl Fixture {
    fn ran(&mut self, approval: Approval, started: std::time::SystemTime) -> RunReport {
        match self.run_at(approval, RunContext::Interactive, started) {
            RunOutcome::Ran(report) => report,
            RunOutcome::NeedsApproval(preview) => panic!("unexpected approval: {preview:?}"),
        }
    }

    fn undo_at(&mut self, started: std::time::SystemTime) -> UndoReport {
        let journal = self.journal.clone().expect("a journaled run");
        let prepared = self.prepare();
        let mut store = self.store();
        prepared
            .undo(
                journal,
                started,
                &mut |planned, commit| store.apply(planned, commit),
                &mut proceed,
            )
            .unwrap()
    }
}

/// PLAN.md §3.6: a Backup target that cannot hold `.foldover` gets
/// nothing of Foldover's: no identity, lease or archive. What a run
/// replaces there is deleted, leftovers too, and undo is refused.
#[test]
fn a_backup_target_without_records_keeps_nothing_of_foldovers() {
    for kind in [RightKind::Local, RightKind::Sftp] {
        if kind == RightKind::Sftp && sftp_server().is_none() {
            eprintln!("sftp-server not found; set FOLDOVER_SFTP_SERVER to run SFTP tests");
            continue;
        }
        backup_without_records(kind);
    }

    // Kept in both folders, the records stop the first run before it
    // writes anything.
    let mut both = fixture(SyncMode::Backup { source: Side::Left });
    fs::write(both.right.path().join(".foldover"), b"").unwrap();
    fs::write(both.left.path().join("file"), b"x").unwrap();
    let prepared = both.prepare();
    let mut store = both.store();
    let refused = prepared.execute(
        Approval::default(),
        RunContext::Reviewed,
        STARTED,
        &mut |planned, commit| store.apply(planned, commit),
        &mut proceed,
        &NoProgress,
    );
    assert!(matches!(
        refused,
        Err(RunError::IdentityWrite {
            side: Side::Right,
            ..
        })
    ));
    assert!(!both.right.path().join("file").exists());
}

fn backup_without_records(kind: RightKind) {
    let mut backup = fixture(SyncMode::Backup { source: Side::Left });
    backup.records = foldover_types::FolderRecords::SourceOnly;
    backup.right_kind = kind;
    let target = backup.right.path().to_owned();
    // A file where `.foldover` would go: the folder cannot hold one.
    fs::write(target.join(".foldover"), b"").unwrap();
    fs::write(backup.left.path().join("edited"), b"first").unwrap();
    let report = backup.sync();
    assert_eq!(report.copied(), 1);
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert!(backup.identities.side(Side::Right).is_some());
    assert_eq!(report.archived_in(), SideCounts::default());

    fs::write(backup.left.path().join("edited"), b"second version").unwrap();
    fs::write(target.join(".foldover-tmp-deadbeef"), b"left behind").unwrap();
    let report = backup.sync();
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!((report.copied(), report.recovered()), (1, 1));
    // The replaced version and the leftover were deleted, not archived.
    assert_eq!(report.archived_in(), SideCounts::default());
    assert_eq!(fs::read(target.join("edited")).unwrap(), b"second version");
    let mut names: Vec<_> = fs::read_dir(&target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, [".foldover", "edited"]);
    assert_eq!(fs::read(target.join(".foldover")).unwrap(), b"");

    let journal = backup.journal.clone().expect("a journaled run");
    let prepared = backup.prepare();
    let mut store = backup.store();
    let undo = prepared.undo(
        journal,
        STARTED,
        &mut |planned, commit| store.apply(planned, commit),
        &mut proceed,
    );
    assert!(matches!(
        undo,
        Err(RunError::UndoUnavailable { side: Side::Right })
    ));
}

/// PLAN.md §4.7: a file one folder moved arrives in the other as a
/// rename, not a copy and an archive, and undo moves it back.
#[test]
fn moved_files_are_renamed_on_the_other_side_and_undo_moves_them_back() {
    use std::os::unix::fs::MetadataExt;

    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::create_dir(left.join("photos")).unwrap();
    fs::write(left.join("photos/a.jpg"), b"a").unwrap();
    fs::write(left.join("photos/b.jpg"), b"b").unwrap();
    pair.sync();
    let inode = fs::metadata(right.join("photos/a.jpg")).unwrap().ino();

    fs::create_dir(left.join("album")).unwrap();
    fs::rename(left.join("photos/a.jpg"), left.join("album/a.jpg")).unwrap();
    let preview = pair.prepare().preview();
    let moved: Vec<_> = preview
        .items()
        .iter()
        .filter(|item| matches!(item.action(), Action::Move { on: Side::Right }))
        .map(|item| (item.path().clone(), item.moved_from().cloned()))
        .collect();
    assert_eq!(moved, [(path(b"album/a.jpg"), Some(path(b"photos/a.jpg")))]);
    assert_eq!(preview.deletions(Side::Right).deletions(), 0);

    let report = pair.ran(Approval::default(), at(1));
    assert!(report.failures().is_empty(), "{:?}", report.failures());
    assert_eq!((report.moved(), report.archived()), (1, 0));
    assert_eq!(
        fs::metadata(right.join("album/a.jpg")).unwrap().ino(),
        inode
    );
    assert!(!right.join("photos/a.jpg").exists());
    assert!(pair.prepare().preview().items().is_empty());

    let undone = pair.undo_at(at(2));
    assert!(undone.not_undone().is_empty(), "{:?}", undone.not_undone());
    assert_eq!(
        fs::metadata(right.join("photos/a.jpg")).unwrap().ino(),
        inode
    );
    assert!(!right.join("album/a.jpg").exists());
}

/// Review of moves: a move that also brought new metadata went back
/// with it, as undo leaves metadata, but the old path got its base from
/// before the run; the next preview called the moved-back file edited
/// on one side and deleted on the other.
#[test]
fn undoing_a_move_that_brought_new_metadata_leaves_no_conflict() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("a.txt"), b"a").unwrap();
    pair.sync();

    // Same content, a new modification time and a new name.
    let edited = std::time::SystemTime::now() - Duration::from_secs(3_600);
    fs::File::options()
        .write(true)
        .open(left.join("a.txt"))
        .unwrap()
        .set_modified(edited)
        .unwrap();
    fs::rename(left.join("a.txt"), left.join("b.txt")).unwrap();
    let report = pair.ran(Approval::default(), at(1));
    assert_eq!(
        (report.moved(), report.copied()),
        (1, 0),
        "{:?}",
        report.failures()
    );

    let undone = pair.undo_at(at(2));
    assert!(undone.not_undone().is_empty(), "{:?}", undone.not_undone());
    assert!(right.join("a.txt").exists());

    let preview = pair.prepare().preview();
    let actions: Vec<_> = preview.items().iter().map(|item| item.action()).collect();
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::Conflict(_))),
        "{actions:?}"
    );
    // Syncing again redoes the move.
    assert!(
        actions
            .iter()
            .any(|action| matches!(action, Action::Move { on: Side::Right })),
        "{actions:?}"
    );
}

#[test]
fn undo_reverts_the_newest_run_and_the_next_preview_shows_the_redo() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("edit.txt"), b"v1").unwrap();
    fs::write(left.join("gone.txt"), b"g").unwrap();
    fs::write(left.join("keep.txt"), b"k").unwrap();
    pair.sync();
    let before = pair.base.clone();

    fs::write(left.join("edit.txt"), b"version 2").unwrap();
    fs::remove_file(left.join("gone.txt")).unwrap();
    fs::write(left.join("new.txt"), b"n").unwrap();
    fs::create_dir(left.join("folder")).unwrap();
    fs::write(left.join("folder/x.txt"), b"x").unwrap();
    let report = pair.ran(Approval::new(0, 1), at(1));
    assert_eq!((report.copied(), report.archived()), (4, 1));

    let undo = pair.undo_at(at(2));
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert_eq!((undo.removed(), undo.restored(), undo.beside()), (3, 2, 0));
    assert_eq!(fs::read(right.join("edit.txt")).unwrap(), b"v1");
    assert_eq!(fs::read(right.join("gone.txt")).unwrap(), b"g");
    assert!(!right.join("new.txt").exists());
    assert!(!right.join("folder").exists());
    // What the run created waits in the undo's own archive.
    let archive = right.join(".foldover/archive").join(undo.archive());
    assert_eq!(fs::read(archive.join("new.txt")).unwrap(), b"n");
    assert_eq!(fs::read(archive.join("folder/x.txt")).unwrap(), b"x");

    // The base is back to before the run, and the journal is spent.
    assert_eq!(pair.base, before);
    assert!(pair.journal.is_none());
    // Syncing again would redo exactly what was undone.
    assert_eq!(pair.prepare().preview().items().len(), 5);
}

/// ADR 0056, ADR 0057: before an undo writes a path, it drops that path's
/// stored observation, since a put-back can keep size and time.
#[test]
fn undo_forgets_the_observations_of_what_it_writes() {
    let mut pair = fixture(SyncMode::Sync);
    let left = pair.left.path().to_owned();
    fs::write(left.join("edit.txt"), b"v1").unwrap();
    fs::write(left.join("gone.txt"), b"g").unwrap();
    pair.sync();
    fs::write(left.join("edit.txt"), b"version 2").unwrap();
    fs::remove_file(left.join("gone.txt")).unwrap();
    fs::write(left.join("new.txt"), b"n").unwrap();
    pair.ran(Approval::new(0, 1), at(1));

    let journal = pair.journal.clone().expect("a journaled run");
    let prepared = pair.prepare();
    let mut store = pair.store();
    let mut forgotten = Vec::new();
    prepared
        .undo(
            journal,
            at(2),
            &mut |planned, commit| {
                if let Commit::Undoing {
                    forgotten: paths, ..
                } = &commit
                {
                    forgotten.extend_from_slice(paths);
                }
                store.apply(planned, commit)
            },
            &mut proceed,
        )
        .unwrap();
    forgotten.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        forgotten,
        [
            (Side::Right, path(b"edit.txt")),
            (Side::Right, path(b"gone.txt")),
            (Side::Right, path(b"new.txt")),
        ]
    );
}

/// What a run's commits did to the stored observations: the paths whose
/// rows they replaced, and those whose rows they dropped, each sorted by
/// side and then path.
struct Observations {
    report: RunReport,
    stored: Vec<(Side, SyncPath)>,
    forgotten: Vec<(Side, SyncPath)>,
}

fn observations(prepared: PairRun, pair: &mut Fixture, context: RunContext) -> Observations {
    let mut store = pair.store();
    let (mut stored, mut forgotten) = (Vec::new(), Vec::new());
    let outcome = prepared
        .execute(
            Approval::new(0, 1),
            context,
            at(1),
            &mut |planned, commit| {
                if let Commit::Base {
                    observed,
                    forgotten: paths,
                    ..
                } = &commit
                {
                    stored.extend(
                        observed
                            .iter()
                            .map(|(side, entry)| (*side, entry.path.clone())),
                    );
                    forgotten.extend_from_slice(paths);
                }
                store.apply(planned, commit)
            },
            &mut proceed,
            &NoProgress,
        )
        .unwrap();
    let RunOutcome::Ran(report) = outcome else {
        panic!("expected a run");
    };
    let in_order = |a: &(Side, SyncPath), b: &(Side, SyncPath)| {
        (a.0 as usize, &a.1).cmp(&(b.0 as usize, &b.1))
    };
    stored.sort_by(in_order);
    forgotten.sort_by(in_order);
    Observations {
        report,
        stored,
        forgotten,
    }
}

/// ADR 0056: a write stores what it left, or the next run reads the entry.
/// The observation stored before the run describes what the write
/// replaced, and on an SFTP folder a replacement with its size and time
/// would pass for it (ADR 0057), so a write that reports nothing drops
/// it. Memory folders report nothing.
#[test]
fn a_write_that_reports_no_observation_forgets_the_stored_one() {
    let mut pair = fixture(SyncMode::Sync);
    let folders = [
        foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
        foldover_sim::MemoryEndpoint::new(foldover_sim::Quirks::default()),
    ];
    pair.memory = Some(folders.clone());
    let [left, right] = &folders;
    left.put_file(b"new.txt", b"n").unwrap();
    right.put_file(b"edit.txt", b"v1").unwrap();

    let run = observations(pair.prepare(), &mut pair, RunContext::Reviewed);
    assert_eq!(run.report.copied(), 2, "{:?}", run.report.failures());
    assert!(run.stored.is_empty());
    assert_eq!(
        run.forgotten,
        [
            (Side::Left, path(b"edit.txt")),
            (Side::Right, path(b"new.txt")),
        ]
    );
}

#[test]
fn a_landed_move_keeps_its_base_when_the_source_changes_before_metadata_copy() {
    let mut pair = fixture(SyncMode::Sync);
    let left = pair.left.path().to_owned();
    let right = pair.right.path().to_owned();
    fs::write(left.join("a"), b"same").unwrap();
    assert!(pair.sync().failures().is_empty());
    let before = pair.base[&path(b"a")];
    fs::rename(left.join("a"), left.join("b")).unwrap();
    let source = fs::File::options()
        .write(true)
        .open(left.join("b"))
        .unwrap();
    let now = std::time::SystemTime::now();
    source
        .set_modified(now - Duration::from_secs(3600))
        .unwrap();
    let prepared = pair.prepare();
    // The destination can complete the rename, but the metadata source
    // no longer matches the observation used to plan it.
    source
        .set_modified(now - Duration::from_secs(7200))
        .unwrap();
    let outcome = observations(prepared, &mut pair, RunContext::Interactive);
    assert!(!outcome.report.failures().is_empty());
    assert!(!right.join("a").exists());
    assert_eq!(fs::read(right.join("b")).unwrap(), b"same");
    assert!(!pair.base.contains_key(&path(b"a")));
    assert_eq!(pair.base.get(&path(b"b")), Some(&before));
    assert!(outcome.forgotten.contains(&(Side::Left, path(b"b"))));
    let next = pair.sync();
    assert!(next.failures().is_empty());
    assert_eq!(next.updated(), 1);
}

#[test]
fn an_unverified_metadata_write_keeps_the_base_and_drops_both_snapshots() {
    use std::os::unix::fs::PermissionsExt;

    let mut pair = fixture(SyncMode::Sync);
    let directory = pair.left.path().join("folder");
    fs::create_dir(&directory).unwrap();
    let source = directory.join("file");
    fs::write(&source, b"same").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(pair.sync().failures().is_empty());
    let name = path(b"folder/file");
    let before = pair.base[&name];
    let target = pair.right.path().join("folder");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();
    // A privileged test runner may be able to create files despite the mode.
    let probe = target.join("permission-check");
    if fs::File::create_new(&probe).is_ok() {
        fs::remove_file(probe).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    fs::set_permissions(source, fs::Permissions::from_mode(0o755)).unwrap();
    let outcome = observations(pair.prepare(), &mut pair, RunContext::Interactive);
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        outcome.report.failures().is_empty(),
        "{:?}",
        outcome.report.failures()
    );
    assert_eq!(outcome.report.updated(), 1);
    assert_eq!(pair.base[&name], before);
    assert!(outcome.forgotten.contains(&(Side::Left, name.clone())));
    assert!(outcome.forgotten.contains(&(Side::Right, name.clone())));
    assert_ne!(
        fs::metadata(target.join("file"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    assert!(pair.sync().failures().is_empty());
    assert_ne!(pair.base[&name], before);
}

/// A copy into a local folder stores what it left. An archive and a move
/// empty their old paths, and a move reports nothing for its new one:
/// those stored observations go with the batch.
#[test]
fn archives_and_moves_forget_the_paths_they_change() {
    let mut pair = fixture(SyncMode::Sync);
    let left = pair.left.path().to_owned();
    fs::write(left.join("gone.txt"), b"g").unwrap();
    fs::write(left.join("old.txt"), b"moved").unwrap();
    pair.sync();
    fs::remove_file(left.join("gone.txt")).unwrap();
    fs::rename(left.join("old.txt"), left.join("new.txt")).unwrap();
    fs::write(left.join("made.txt"), b"m").unwrap();

    let run = observations(pair.prepare(), &mut pair, RunContext::Interactive);
    assert!(
        run.report.failures().is_empty(),
        "{:?}",
        run.report.failures()
    );
    assert_eq!(
        (
            run.report.copied(),
            run.report.archived(),
            run.report.moved()
        ),
        (1, 1, 1)
    );
    assert_eq!(run.stored, [(Side::Right, path(b"made.txt"))]);
    assert_eq!(
        run.forgotten,
        [
            (Side::Right, path(b"gone.txt")),
            (Side::Right, path(b"new.txt")),
            (Side::Right, path(b"old.txt")),
        ]
    );
}

/// ADR 0057: a copy that fails on what its source held contradicts the
/// source's stored observation as well. Where a pair trusts remote stats
/// in every folder that may be a reused version, and the copy would fail
/// the same way every run until the file's weekly reread.
#[test]
fn a_copy_that_finds_its_source_changed_forgets_both_sides() {
    let mut pair = fixture(SyncMode::Sync);
    let left = pair.left.path().to_owned();
    fs::write(left.join("a.txt"), b"planned").unwrap();
    let prepared = pair.prepare();
    fs::write(left.join("a.txt"), b"changed since").unwrap();

    let run = observations(prepared, &mut pair, RunContext::Reviewed);
    assert_eq!(
        run.report.failures().len(),
        1,
        "{:?}",
        run.report.failures()
    );
    assert!(run.stored.is_empty());
    assert_eq!(
        run.forgotten,
        [(Side::Left, path(b"a.txt")), (Side::Right, path(b"a.txt"))]
    );
}

/// ADR 0055: a run continuing an interrupted one keeps its journal, and
/// Undo reverts both, newest first, each from its own archive folder.
fn two_replacements(kind: RightKind) -> Fixture {
    let mut pair = fixture(SyncMode::Sync);
    pair.right_kind = kind;
    let source = pair.left.path().join("notes");
    fs::write(&source, b"original").unwrap();
    pair.sync();
    fs::write(&source, b"first edit").unwrap();
    pair.ran(Approval::default(), at(2));
    pair.continuation = crate::JournalContinuation::Continue;
    fs::write(&source, b"second edit").unwrap();
    pair.ran(Approval::default(), at(1));
    pair
}

#[test]
fn chained_undo_restores_successive_replacements_of_one_file() {
    for kind in [RightKind::Local, RightKind::Sftp] {
        if kind == RightKind::Sftp && sftp_server().is_none() {
            continue;
        }
        let mut pair = two_replacements(kind);
        let original = pair.journal.as_ref().unwrap().runs[0].entries[0]
            .before
            .unwrap();
        let undo = pair.undo_at(at(3));
        assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
        assert_eq!(undo.restored(), 2);
        assert_eq!(
            fs::read(pair.right.path().join("notes")).unwrap(),
            b"original"
        );
        assert_eq!(pair.base.get(&path(b"notes")), Some(&original));
        let archived: Vec<_> = fs::read_dir(pair.right.path().join(".foldover/archive"))
            .unwrap()
            .filter_map(|d| fs::read(d.unwrap().path().join("notes")).ok())
            .collect();
        assert!(
            archived.contains(&b"first edit".to_vec())
                && archived.contains(&b"second edit".to_vec())
        );
    }
}

#[test]
fn chained_undo_preserves_a_persons_edit_even_if_an_older_run_wrote_that_version() {
    let mut pair = two_replacements(RightKind::Local);
    let target = pair.right.path().join("notes");
    let newest = &pair.journal.as_ref().unwrap().runs[1].run;
    fs::rename(
        pair.right
            .path()
            .join(".foldover/archive")
            .join(newest)
            .join("notes"),
        &target,
    )
    .unwrap();
    let undo = pair.undo_at(at(3));
    assert_eq!(undo.not_undone().len(), 2);
    assert_eq!(undo.restored(), 0);
    assert_eq!(fs::read(&target).unwrap(), b"first edit");
}

#[test]
fn restarting_chained_undo_keeps_a_persons_file_after_a_restore_beside_it() {
    for last_name in ["notes", "renamed"] {
        let mut pair = fixture(SyncMode::Sync);
        let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
        fs::write(left.join("keep"), b"keep").unwrap();
        fs::write(left.join("notes"), b"original").unwrap();
        pair.sync();
        fs::write(left.join("notes"), b"first edit").unwrap();
        fs::write(left.join("unrelated"), b"created in the earlier run").unwrap();
        pair.ran(Approval::default(), at(1));
        pair.continuation = crate::JournalContinuation::Continue;
        if last_name != "notes" {
            fs::rename(left.join("notes"), left.join(last_name)).unwrap();
            assert_eq!(pair.ran(Approval::default(), at(2)).moved(), 1);
        }
        fs::remove_file(left.join(last_name)).unwrap();
        let removed = pair.ran(Approval::new(0, 1), at(3));

        // A person independently puts the older version back at its old path.
        let current = right.join(last_name);
        let archived = right
            .join(".foldover/archive")
            .join(removed.archive())
            .join(last_name);
        fs::hard_link(&archived, &current).unwrap();
        if last_name != "notes" {
            fs::hard_link(&archived, right.join("notes")).unwrap();
        }
        let journal = pair.journal.clone().unwrap();
        let prepared = pair.prepare();
        let stopped = std::cell::Cell::new(false);
        let mut store = pair.store();
        let first = prepared
            .undo(
                journal,
                at(4),
                &mut |revision, commit| {
                    let applied = matches!(commit, Commit::Undid { .. });
                    store.apply(revision, commit)?;
                    if applied {
                        stopped.set(true);
                    }
                    Ok(())
                },
                &mut || {
                    if stopped.get() {
                        ScanControl::Cancel
                    } else {
                        ScanControl::Continue
                    }
                },
            )
            .unwrap();
        assert_eq!(first.completion(), Completion::Cancelled);
        assert_eq!(first.beside(), 1);
        assert_eq!(fs::read(&current).unwrap(), b"first edit");

        let resumed = pair.undo_at(at(5));
        assert_eq!(resumed.restored(), 0);
        assert_eq!(resumed.removed(), 1);
        assert!(!right.join("unrelated").exists());
        assert_eq!(fs::read(right.join("notes")).unwrap(), b"first edit");
        assert_eq!(fs::read(&current).unwrap(), b"first edit");
    }
}

#[test]
fn chained_undo_checks_all_folder_identities_before_and_between_runs() {
    let mut pair = two_replacements(RightKind::Local);
    let mut mismatched = pair.journal.clone().unwrap();
    let different = EndpointId::from_bytes([7; 16]);
    mismatched.runs[0].identities.as_mut().unwrap()[1] = different;
    let undo = pair.prepare().undo(
        mismatched,
        at(3),
        &mut |_, _| panic!("mismatched folders committed"),
        &mut proceed,
    );
    assert!(matches!(
        undo,
        Err(RunError::IdentityChanged { side: Side::Right })
    ));
    let current = pair.right.path().join("notes");
    assert_eq!(fs::read(&current).unwrap(), b"second edit");

    let journal = pair.journal.clone().unwrap();
    let prepared = pair.prepare();
    let identity = pair.right.path().join(".foldover/id");
    let mut store = pair.store();
    let undo = prepared.undo(
        journal,
        at(3),
        &mut |revision, commit| {
            let completed = matches!(commit, Commit::Undid { .. });
            store.apply(revision, commit)?;
            if completed {
                fs::write(&identity, format!("{different}\n")).unwrap();
            }
            Ok(())
        },
        &mut proceed,
    );
    assert!(matches!(
        undo,
        Err(RunError::IdentityChanged { side: Side::Right })
    ));
    assert_eq!(fs::read(&current).unwrap(), b"first edit");
}

#[test]
fn chained_undo_restores_the_initial_absence_of_a_refilled_folder() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("keep"), b"keep").unwrap();
    pair.sync();
    let before = pair.base.clone();

    fs::create_dir(left.join("dir")).unwrap();
    fs::write(left.join("dir/file"), b"new").unwrap();
    pair.ran(Approval::default(), at(1));
    pair.continuation = crate::JournalContinuation::Continue;
    fs::remove_dir_all(left.join("dir")).unwrap();
    pair.ran(Approval::new(0, 2), at(2));

    let undo = pair.undo_at(at(3));
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert!(!right.join("dir").exists());
    assert_eq!(pair.base, before);
}

#[test]
fn chained_undo_resumes_repeated_replacements_from_the_committed_batch() {
    let mut pair = two_replacements(RightKind::Local);
    let journal = pair.journal.clone().unwrap();
    let prepared = pair.prepare();
    let cancelled = std::cell::Cell::new(false);
    let mut store = pair.store();
    let undo = prepared
        .undo(
            journal,
            at(3),
            &mut |revision, commit| {
                if matches!(commit, Commit::Undid { .. }) {
                    cancelled.set(true);
                }
                store.apply(revision, commit)
            },
            &mut || {
                if cancelled.get() {
                    ScanControl::Cancel
                } else {
                    ScanControl::Continue
                }
            },
        )
        .unwrap();
    assert_eq!(undo.completion(), Completion::Cancelled);
    assert_eq!(
        fs::read(pair.right.path().join("notes")).unwrap(),
        b"first edit"
    );
    let resumed = pair.undo_at(at(4));
    assert!(
        resumed.not_undone().is_empty(),
        "{:?}",
        resumed.not_undone()
    );
    assert_eq!(
        fs::read(pair.right.path().join("notes")).unwrap(),
        b"original"
    );
}

#[test]
fn an_ambiguous_legacy_chain_is_preserved_without_undoing_related_paths() {
    let pair = two_replacements(RightKind::Local);
    let mut journal = pair.journal.as_ref().unwrap().clone();
    for run in &mut journal.runs {
        run.legacy_order = true;
    }
    let prepared = pair.prepare();
    let undo = prepared.undo(
        journal,
        at(3),
        &mut |_, _| panic!("ambiguous undo committed"),
        &mut proceed,
    );
    assert!(matches!(undo, Err(RunError::UndoOrderUnknown)));
    assert_eq!(
        fs::read(pair.right.path().join("notes")).unwrap(),
        b"second edit"
    );
}

#[test]
fn undo_reverts_an_interrupted_run_and_the_run_that_continued_it() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("first.txt"), b"v1").unwrap();
    fs::write(left.join("second.txt"), b"s1").unwrap();
    fs::write(left.join("gone.txt"), b"g").unwrap();
    pair.sync();
    let before = pair.base.clone();

    // The interrupted run got as far as one replace and one archive.
    fs::write(left.join("first.txt"), b"version 2").unwrap();
    fs::remove_file(left.join("gone.txt")).unwrap();
    pair.ran(Approval::new(0, 1), at(1));
    pair.continuation = crate::JournalContinuation::Continue;

    // The run continuing it did the rest.
    fs::write(left.join("second.txt"), b"s2").unwrap();
    fs::write(left.join("new.txt"), b"n").unwrap();
    pair.ran(Approval::default(), at(2));
    let chain = &mut pair.journal.as_mut().unwrap().runs;
    assert_eq!(chain.len(), 2);
    // These unrelated legacy writes can still be undone after upgrade.
    for run in chain {
        run.legacy_order = true;
    }
    let undo = pair.undo_at(at(3));
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert_eq!((undo.removed(), undo.restored()), (1, 3));
    assert_eq!(fs::read(right.join("first.txt")).unwrap(), b"v1");
    assert_eq!(fs::read(right.join("second.txt")).unwrap(), b"s1");
    assert_eq!(fs::read(right.join("gone.txt")).unwrap(), b"g");
    assert!(!right.join("new.txt").exists());
    assert_eq!(pair.base, before);
    assert!(pair.journal.is_none());
}

/// Review: a first sync records the pair's identities only when it
/// finishes, so Undo refused one a person stopped, as a sync that
/// "changed nothing", although its journal held every file it copied.
/// It now reverts it, in the folders that run wrote and no other.
#[test]
fn undo_reverts_a_first_sync_that_stopped_before_it_finished() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("left");
    let right = directory.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    // More than a batch, so the stop comes after a commit.
    let count = 2 * COMMIT_BATCH;
    for index in 0..count {
        fs::write(left.join(format!("file-{index}")), b"content").unwrap();
    }
    let location = foldover_state::StateLocation::Directory(directory.path().join("state"));
    let mut engine = crate::Engine::open(&location).unwrap();
    let draft = PairDraft::new(
        "Stopped".into(),
        root(&left),
        root(&right),
        SyncMode::Backup { source: Side::Left },
    )
    .unwrap();
    let pair = engine.create_pair(&draft).unwrap();
    let prepare = |engine: &crate::Engine| {
        PairRun::prepare(
            engine.run_inputs(pair.id()).unwrap(),
            &mut proceed,
            &NoProgress,
        )
        .unwrap()
    };

    // The person stops the first sync once its first batch is stored.
    let committed = Cell::new(false);
    let RunOutcome::Ran(report) = prepare(&engine)
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |revision, commit| {
                let batch = matches!(commit, Commit::Base { journal, .. } if !journal.is_empty());
                engine.commit_run(pair.id(), revision, commit)?;
                committed.set(committed.get() || batch);
                Ok(())
            },
            &mut || match committed.get() {
                true => ScanControl::Cancel,
                false => ScanControl::Continue,
            },
            &NoProgress,
        )
        .unwrap()
    else {
        panic!("a reviewed first sync runs")
    };
    assert_eq!(report.completion(), Completion::Cancelled);
    let copied = report.copied();
    assert!(copied > 0 && copied < count as u64, "{copied}");
    assert!(!engine.first_synced(pair.id()).unwrap());
    let user_files = || {
        fs::read_dir(&right)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_name() != ".foldover")
            .count() as u64
    };
    assert_eq!(user_files(), copied);

    let undo = |engine: &mut crate::Engine, started| {
        let journal = engine.journal(pair.id()).unwrap().expect("a journal");
        prepare(engine).undo(
            journal,
            started,
            &mut |revision, commit| engine.commit_run(pair.id(), revision, commit),
            &mut proceed,
        )
    };

    // Another folder at the same path is not the one the run wrote.
    let identity = right.join(".foldover/id");
    let wrote = fs::read(&identity).unwrap();
    let other = EndpointId::from_bytes([9; 16]);
    fs::write(&identity, format!("{other}\n")).unwrap();
    let refused = undo(&mut engine, at(1));
    assert!(
        matches!(
            refused,
            Err(RunError::IdentityChanged { side: Side::Right })
        ),
        "{refused:?}"
    );
    assert_eq!(user_files(), copied);

    fs::write(&identity, wrote).unwrap();
    let undone = undo(&mut engine, at(2)).unwrap();
    assert_eq!(undone.completion(), Completion::Finished);
    assert!(undone.not_undone().is_empty(), "{:?}", undone.not_undone());
    assert_eq!(undone.removed(), copied);
    assert_eq!(user_files(), 0);
    assert!(engine.journal(pair.id()).unwrap().is_none());
    assert!(engine.run_inputs(pair.id()).unwrap().base.is_empty());
    // Still a first sync: the next one is reviewed again.
    assert!(!engine.first_synced(pair.id()).unwrap());
}

/// A run an older agent journaled kept no identities: Undo checks its
/// folders against the pair's, as before, and refuses it while the pair
/// has none rather than take whatever folders are there.
#[test]
fn undo_checks_a_run_journaled_without_identities_against_the_pairs() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("keep.txt"), b"k").unwrap();
    pair.sync();
    fs::write(left.join("new.txt"), b"n").unwrap();
    pair.ran(Approval::default(), at(1));
    for run in &mut pair.journal.as_mut().expect("a journaled run").runs {
        run.identities = None;
    }

    let recorded = pair.identities;
    pair.identities = RecordedIdentities::default();
    let journal = pair.journal.clone().unwrap();
    let prepared = pair.prepare();
    let mut store = pair.store();
    let refused = prepared.undo(
        journal,
        at(2),
        &mut |planned, commit| store.apply(planned, commit),
        &mut proceed,
    );
    assert!(
        matches!(refused, Err(RunError::UndoUnconfirmed)),
        "{refused:?}"
    );
    assert!(right.join("new.txt").exists());

    pair.identities = recorded;
    let undone = pair.undo_at(at(3));
    assert!(undone.not_undone().is_empty(), "{:?}", undone.not_undone());
    assert_eq!(undone.removed(), 1);
    assert!(!right.join("new.txt").exists());
    assert!(right.join("keep.txt").exists());
}

#[test]
fn undo_preserves_unproven_archive_absences_but_removes_known_creates() {
    let mut pair = fixture(SyncMode::Mirror { source: Side::Left });
    fs::write(pair.left.path().join("gone"), b"archived").unwrap();
    fs::write(pair.left.path().join("stable"), b"keep").unwrap();
    pair.sync();
    fs::remove_file(pair.left.path().join("gone")).unwrap();
    fs::write(pair.left.path().join("created"), b"undo me").unwrap();
    let report = pair.ran(Approval::new(0, 1), at(1));
    assert_eq!((report.archived(), report.copied()), (1, 1));
    assert!(!pair.base.contains_key(&path(b"gone")));
    let journal = pair.journal.clone().unwrap();
    let churn = ChurnOnList {
        root: pair.right.path().to_path_buf(),
        side: Side::Right,
        changed: std::cell::Cell::new(false),
    };
    let prepared = PairRun::prepare(pair.inputs(), &mut proceed, &churn).unwrap();
    assert!(churn.changed.get());
    for side in [Side::Left, Side::Right] {
        assert!(
            !prepared
                .observation(side)
                .entries()
                .contains_key(&path(b"gone"))
        );
    }
    assert!(!prepared.uncertain.contains(&path(b"gone")));
    let mut store = pair.store();
    let report = prepared
        .undo(
            journal,
            at(2),
            &mut |revision, commit| store.apply(revision, commit),
            &mut proceed,
        )
        .unwrap();
    assert_eq!(report.restored(), 0);
    assert_eq!(report.removed(), 1);
    assert_eq!(report.not_undone().len(), 1);
    assert_eq!(report.not_undone()[0].path(), Some(&path(b"gone")));
    assert!(!pair.right.path().join("gone").exists());
    assert!(!pair.right.path().join("created").exists());
    assert!(!pair.base.contains_key(&path(b"gone")));
    assert!(!pair.base.contains_key(&path(b"created")));
}

#[test]
fn undo_skips_unreadable_branches_without_changing_their_base() {
    use std::os::unix::fs::PermissionsExt;

    let mut pair = fixture(SyncMode::Sync);
    fs::create_dir(pair.left.path().join("private")).unwrap();
    fs::write(pair.left.path().join("private/keep"), b"original").unwrap();
    fs::write(pair.left.path().join("safe"), b"copy me").unwrap();
    pair.sync();
    let base = pair.base.clone();
    fs::set_permissions(
        pair.right.path().join("private"),
        fs::Permissions::from_mode(0o0),
    )
    .unwrap();

    let report = pair.undo_at(at(1));
    assert_eq!(report.removed(), 1);
    assert_eq!(report.not_undone().len(), 2);
    for name in [b"private".as_slice(), b"private/keep"] {
        assert_eq!(pair.base[&path(name)], base[&path(name)]);
    }
    assert!(!pair.right.path().join("safe").exists());
    fs::set_permissions(
        pair.right.path().join("private"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert_eq!(
        fs::read(pair.right.path().join("private/keep")).unwrap(),
        b"original"
    );
}

#[test]
fn undo_leaves_entries_changed_since_the_run_and_says_why() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("keep.txt"), b"k").unwrap();
    pair.sync();
    fs::write(left.join("new.txt"), b"n").unwrap();
    pair.ran(Approval::default(), at(1));
    fs::write(right.join("new.txt"), b"edited in B").unwrap();

    let undo = pair.undo_at(at(2));
    assert_eq!(undo.removed(), 0);
    assert_eq!(undo.not_undone().len(), 1);
    assert_eq!(undo.not_undone()[0].path(), Some(&path(b"new.txt")));
    assert!(undo.not_undone()[0].message().starts_with("Changed since"));
    assert_eq!(fs::read(right.join("new.txt")).unwrap(), b"edited in B");
    assert!(pair.journal.is_none());
}

#[test]
fn undo_puts_a_removed_folder_back_with_its_files() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("keep.txt"), b"k").unwrap();
    fs::create_dir(left.join("dir")).unwrap();
    fs::write(left.join("dir/a"), b"a").unwrap();
    fs::write(left.join("dir/b"), b"b").unwrap();
    pair.sync();
    let before = pair.base.clone();
    fs::remove_dir_all(left.join("dir")).unwrap();
    let report = pair.ran(Approval::new(0, 3), at(1));
    assert_eq!(report.archived(), 3);
    // The two files went to the archive; the folder was only removed.
    assert_eq!(report.archived_in(), SideCounts { left: 0, right: 2 });
    assert!(!right.join("dir").exists());

    let undo = pair.undo_at(at(2));
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert_eq!(undo.restored(), 3);
    // Everything came out of the run's archive; none went into the undo's.
    assert_eq!(undo.archived_in(), SideCounts::default());
    assert_eq!(fs::read(right.join("dir/a")).unwrap(), b"a");
    assert_eq!(fs::read(right.join("dir/b")).unwrap(), b"b");
    assert_eq!(pair.base, before);
}

#[test]
fn undo_keeps_the_newer_version_when_the_earlier_one_left_the_archive() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("edit.txt"), b"v1").unwrap();
    pair.sync();
    fs::write(left.join("edit.txt"), b"version 2").unwrap();
    let report = pair.ran(Approval::default(), at(1));
    let archived = right
        .join(".foldover/archive")
        .join(report.archive())
        .join("edit.txt");
    fs::remove_file(archived).unwrap();

    let undo = pair.undo_at(at(2));
    assert_eq!(undo.restored(), 0);
    assert_eq!(
        undo.not_undone()[0].message(),
        "The earlier version is no longer in the archive"
    );
    assert_eq!(fs::read(right.join("edit.txt")).unwrap(), b"version 2");
}

/// Review: base restores committed after the reverts could be lost to a
/// crash, leaving a base that makes the next sync propagate the undo.
/// They now commit first; a crash right after that leaves both sides as
/// the run left them under their pre-run base, which plans no writes.
#[test]
fn a_crash_after_an_undo_commits_its_base_plans_no_writes_and_undo_can_retry() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("edit.txt"), b"v1").unwrap();
    fs::write(left.join("gone.txt"), b"g").unwrap();
    fs::write(left.join("keep.txt"), b"k").unwrap();
    pair.sync();
    fs::write(left.join("edit.txt"), b"version 2").unwrap();
    fs::remove_file(left.join("gone.txt")).unwrap();
    fs::write(left.join("new.txt"), b"n").unwrap();
    pair.ran(Approval::new(0, 1), at(1));

    let journal = pair.journal.clone().unwrap();
    let prepared = pair.prepare();
    let mut store = pair.store();
    let error = prepared
        .undo(
            journal,
            at(2),
            &mut |planned, commit| {
                let undoing = matches!(commit, Commit::Undoing { .. });
                store.apply(planned, commit)?;
                if undoing {
                    // The agent dies right after the base commit.
                    return Err(crate::Error::StaleRevision);
                }
                Ok(())
            },
            &mut proceed,
        )
        .unwrap_err();
    assert!(matches!(error, RunError::Commit(_)), "{error:?}");
    assert_eq!(fs::read(right.join("edit.txt")).unwrap(), b"version 2");
    assert!(right.join("new.txt").exists() && !right.join("gone.txt").exists());
    assert!(pair.prepare().preview().items().is_empty());

    let undo = pair.undo_at(at(3));
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert_eq!((undo.removed(), undo.restored()), (1, 2));
    // The undo's archive took the created file and the version it replaced;
    // the removed file came out of the run's archive instead.
    assert_eq!(undo.archived_in(), SideCounts { left: 0, right: 2 });
    assert_eq!(fs::read(right.join("edit.txt")).unwrap(), b"v1");
}

/// Review: a retried undo planned every entry again, so what a cancelled
/// attempt had already put back was listed as no longer archived.
#[test]
fn undoing_again_after_a_cancel_picks_up_only_what_is_left() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    let count = COMMIT_BATCH + 1;
    fs::write(left.join("keep.txt"), b"k").unwrap();
    for index in 0..count {
        fs::write(left.join(format!("{index}.txt")), b"x").unwrap();
    }
    pair.sync();
    let before = pair.base.clone();
    for index in 0..count {
        fs::remove_file(left.join(format!("{index}.txt"))).unwrap();
    }
    pair.ran(Approval::new(0, count as u64), at(1));

    // Cancelled once the first batch is back.
    let journal = pair.journal.clone().unwrap();
    let prepared = pair.prepare();
    let mut store = pair.store();
    let mut checks = 0;
    let undo = prepared
        .undo(
            journal,
            at(2),
            &mut |planned, commit| store.apply(planned, commit),
            &mut || {
                checks += 1;
                if checks > 1 {
                    ScanControl::Cancel
                } else {
                    ScanControl::Continue
                }
            },
        )
        .unwrap();
    assert_eq!(undo.completion(), Completion::Cancelled);
    assert_eq!(undo.restored(), COMMIT_BATCH as u64);

    let undo = pair.undo_at(at(3));
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert_eq!((undo.restored(), undo.beside()), (1, 0));
    // Every file, keep.txt and .foldover.
    assert_eq!(fs::read_dir(&right).unwrap().count(), count + 2);
    assert_eq!(pair.base, before);
    assert!(pair.journal.is_none());
}

impl Fixture {
    /// The versions a fresh preview shows for `name`.
    fn previewed(&self, name: &[u8]) -> (Option<EntryVersion>, Option<EntryVersion>) {
        self.prepare()
            .preview()
            .items()
            .iter()
            .find(|item| item.path() == &path(name))
            .unwrap()
            .versions()
    }

    fn keep(&mut self, side: Side, name: &[u8]) {
        let (left, right) = self.previewed(name);
        self.resolutions.insert(
            path(name),
            foldover_types::Resolution::new(side, left, right),
        );
    }
}

/// PLAN.md §3.8 per-item override: keeping the side a change would have
/// overwritten copies it the other way instead.
#[test]
fn keeping_the_target_side_copies_a_change_the_other_way() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("deleted"), b"d").unwrap();
    fs::write(left.join("edited"), b"v1").unwrap();
    fs::write(left.join("other"), b"o").unwrap();
    pair.sync();
    fs::remove_file(left.join("deleted")).unwrap();
    fs::write(left.join("edited"), b"version 2").unwrap();

    pair.keep(Side::Right, b"deleted");
    pair.keep(Side::Right, b"edited");
    let report = pair.sync();
    assert_eq!((report.copied(), report.archived()), (2, 0));
    // The deletion is undone in A instead of propagated to B.
    assert_eq!(fs::read(left.join("deleted")).unwrap(), b"d");
    // B's version wins in A; A's edit is in A's archive.
    assert_eq!(fs::read(left.join("edited")).unwrap(), b"v1");
    let archive = left.join(".foldover/archive").join(report.archive());
    assert_eq!(fs::read(archive.join("edited")).unwrap(), b"version 2");
    assert_eq!(fs::read(right.join("edited")).unwrap(), b"v1");
    assert!(pair.prepare().preview().items().is_empty());
}

#[test]
fn keeping_a_folder_a_deletion_would_archive_restores_it_with_its_files() {
    let mut pair = fixture(SyncMode::Sync);
    let left = pair.left.path().to_owned();
    fs::write(left.join("keep"), b"k").unwrap();
    fs::create_dir(left.join("dir")).unwrap();
    fs::write(left.join("dir/a"), b"a").unwrap();
    pair.sync();
    fs::remove_dir_all(left.join("dir")).unwrap();

    pair.keep(Side::Right, b"dir");
    let report = pair.sync();
    assert_eq!((report.copied(), report.archived()), (2, 0));
    assert_eq!(fs::read(left.join("dir/a")).unwrap(), b"a");
    assert!(pair.prepare().preview().items().is_empty());
}

#[test]
fn a_skipped_change_and_everything_inside_it_waits_for_another_run() {
    let mut pair = fixture(SyncMode::Sync);
    let (left, right) = (pair.left.path().to_owned(), pair.right.path().to_owned());
    fs::write(left.join("keep"), b"k").unwrap();
    pair.sync();
    fs::write(left.join("later"), b"l").unwrap();
    fs::write(left.join("now"), b"n").unwrap();
    fs::create_dir(left.join("folder")).unwrap();
    fs::write(left.join("folder/inner"), b"i").unwrap();

    for name in [b"later".as_slice(), b"folder"] {
        let (left, right) = pair.previewed(name);
        pair.skips
            .insert(path(name), foldover_types::Skip::new(left, right));
    }
    let preview = pair.prepare().preview();
    assert!(
        preview
            .items()
            .iter()
            .filter(|item| item.path() != &path(b"now"))
            .all(|item| item.action() == Action::KeepTarget),
        "{preview:?}"
    );
    assert_eq!(pair.sync().copied(), 1);
    assert!(right.join("now").exists());
    assert!(!right.join("later").exists() && !right.join("folder").exists());

    // A skip covers what the person saw; an edit since makes it lapse.
    fs::write(left.join("later"), b"edited").unwrap();
    assert_eq!(pair.sync().copied(), 1);
    assert!(right.join("later").exists());

    // Without the skip the rest copies on the next run.
    pair.skips.clear();
    assert_eq!(pair.sync().copied(), 2);
    assert!(right.join("folder/inner").exists());
}

/// Counts what a run reports, as the agent's status does.
#[derive(Default)]
struct Counts {
    listed: std::cell::Cell<u64>,
    checked: std::cell::Cell<u64>,
    planned: std::cell::Cell<(u64, u64)>,
    applied: std::cell::Cell<u64>,
    copied: std::cell::Cell<u64>,
}

impl RunProgress for Counts {
    fn waiting(&self, _: Option<&str>) {}

    fn observed(&self, _: Side, step: ObserveStep) {
        let counter = match step {
            ObserveStep::Listed => &self.listed,
            ObserveStep::Checked => &self.checked,
        };
        counter.set(counter.get() + 1);
    }

    fn planned(&self, changes: u64, bytes: u64) {
        self.planned.set((changes, bytes));
    }

    fn applied(&self, bytes: u64) {
        self.applied.set(self.applied.get() + 1);
        self.copied.set(self.copied.get() + bytes);
    }
}

#[test]
fn runs_report_what_they_observe_plan_and_apply() {
    let pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("a"), b"aaa").unwrap();
    fs::create_dir(pair.left.path().join("dir")).unwrap();
    fs::write(pair.left.path().join("dir/b"), b"bbbbb").unwrap();
    fs::write(pair.right.path().join("c"), b"c").unwrap();

    let counts = Counts::default();
    let prepared = PairRun::prepare(pair.inputs(), &mut proceed, &counts).unwrap();
    assert_eq!((counts.listed.get(), counts.checked.get()), (4, 4));

    let outcome = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |_, _| Ok(()),
            &mut proceed,
            &counts,
        )
        .unwrap();
    assert!(matches!(outcome, RunOutcome::Ran(_)));
    // Four changes: a, dir and dir/b to B; c to A. Folders copy no bytes.
    assert_eq!(counts.planned.get(), (4, 9));
    assert_eq!((counts.applied.get(), counts.copied.get()), (4, 9));
}

/// Review: with only one identity recorded (the other root was changed),
/// the recorded side must still be checked, not adopted, before writes.
#[test]
fn a_recorded_side_must_still_match_when_the_other_side_is_new() {
    let mut pair = fixture(SyncMode::Sync);
    fs::write(pair.left.path().join("file"), b"x").unwrap();
    pair.sync();
    let left = pair.identities.side(Side::Left).unwrap();
    pair.identities = RecordedIdentities::new(Some(left), None);
    pair.right = tempfile::tempdir().unwrap();

    let prepared = pair.prepare();
    // The left disk is swapped while the scan runs.
    let other = EndpointId::from_bytes([9; 16]);
    fs::write(pair.left.path().join(".foldover/id"), format!("{other}\n")).unwrap();
    let error = prepared
        .execute(
            Approval::default(),
            RunContext::Reviewed,
            STARTED,
            &mut |_, commit| {
                assert!(!matches!(commit, Commit::Identities { .. }));
                Ok(())
            },
            &mut proceed,
            &NoProgress,
        )
        .unwrap_err();
    assert!(
        matches!(error, RunError::IdentityChanged { side: Side::Left }),
        "{error:?}"
    );
    assert_eq!(fs::read_dir(pair.right.path()).unwrap().count(), 0);
}

mod simulation;

/// Review of #84: a canary kept unchanged past the pair's age limit was
/// skipped as old, and every run then stopped as if it were missing.
#[test]
fn an_old_canary_still_proves_the_folders() {
    let mut pair = fixture(SyncMode::Sync);
    pair.canary = Some(path(b"canary"));
    let hundred_days = std::time::Duration::from_secs(100 * 24 * 60 * 60);
    for folder in [pair.left.path(), pair.right.path()] {
        fs::write(folder.join("canary"), b"here").unwrap();
        fs::File::options()
            .write(true)
            .open(folder.join("canary"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - hundred_days)
            .unwrap();
    }
    pair.age_limit = Some(30);
    pair.sync();
    fs::write(pair.left.path().join("new"), b"n").unwrap();
    assert_eq!(pair.sync().copied(), 1);

    // Review: exempt from the age limit, a canary that is gone still
    // stops the run.
    fs::remove_file(pair.right.path().join("canary")).unwrap();
    let Err(error) = pair.try_prepare().and_then(|prepared| {
        prepared.execute(
            Approval::default(),
            RunContext::Interactive,
            STARTED,
            &mut |_, _| panic!("nothing may commit"),
            &mut proceed,
            &NoProgress,
        )
    }) else {
        panic!("a run without its canary went ahead");
    };
    assert!(
        matches!(
            error,
            RunError::CanaryMissing {
                side: Side::Right,
                ..
            }
        ),
        "{error:?}"
    );
}

/// Review of #84: a canary a `.foldoverignore` file leaves out was
/// reported missing, sending people to look for a file that is there.
#[test]
fn a_canary_left_out_by_an_ignore_file_says_so() {
    let mut pair = fixture(SyncMode::Sync);
    pair.canary = Some(path(b"canary"));
    for folder in [pair.left.path(), pair.right.path()] {
        fs::write(folder.join("canary"), b"here").unwrap();
    }
    fs::write(pair.left.path().join(".foldoverignore"), b"canary\n").unwrap();
    // Even a preview says so, before anything is compared.
    let Err(error) = pair.try_prepare() else {
        panic!("a run with an excluded canary was prepared");
    };
    assert!(
        matches!(&error, RunError::CanaryExcluded { path } if *path == super::tests::path(b"canary")),
        "{error:?}"
    );
}

/// Preview binding depends on verified versions, never cache timestamps or
/// stat keys. Sharing observations must preserve this equality contract.
#[test]
fn shared_preview_observations_keep_version_only_equality() {
    let version = EntryVersion::new(
        EntryContent::File(Digest::from_bytes([1; Digest::BYTE_LEN])),
        Digest::from_bytes([2; Digest::BYTE_LEN]),
    );
    let first = ObservedEntry::restore(version, &[0; 21]).unwrap();
    let mut changed_key = vec![0; 21];
    changed_key[20] = 1;
    let second = ObservedEntry::restore(version, &changed_key).unwrap();
    assert_ne!(first, second);
    let item = |version| PreviewItem {
        path: path(b"file"),
        action: Action::Copy {
            to: Side::Right,
            change: ChangeKind::Create,
        },
        left: Some(version),
        right: None,
        bytes: 0,
        moved_from: None,
    };
    let preview = |item| Preview {
        pair: fixture_pair(),
        revision: 1,
        items: vec![item],
        left_deletions: DeletionCounts::new(1, 0).unwrap(),
        right_deletions: DeletionCounts::new(0, 0).unwrap(),
        removal_protection: RemovalProtection::Enabled,
        failures: Vec::new(),
    };
    let left = preview(item(first.observed_version()));
    let right = preview(item(second.observed_version()));
    assert_eq!(left, right);
    assert_eq!(left.token(), right.token());
    assert_eq!(left.items()[0].versions(), (Some(version), None));
}

#[test]
fn a_preview_outlives_its_prepared_run() {
    let fixture = fixture(SyncMode::Sync);
    fs::write(fixture.left.path().join("file"), b"kept").unwrap();
    let run = fixture.prepare();
    let preview = run.preview();
    let token = preview.token();
    let versions: Vec<_> = preview.items().iter().map(PreviewItem::versions).collect();
    drop(run);
    assert_eq!(preview.token(), token);
    assert_eq!(
        preview
            .items()
            .iter()
            .map(PreviewItem::versions)
            .collect::<Vec<_>>(),
        versions
    );
}

/// ADR 0057: only a record-keeping Backup's or Mirror's target, which only
/// Foldover writes, trusts remote stats.
#[test]
fn only_record_keeping_targets_trust_remote_stats() {
    let draft = |mode, records| {
        let directory = tempfile::tempdir().unwrap();
        PairDraft::new(
            "Pair".into(),
            root(&directory.path().join("left")),
            root(&directory.path().join("right")),
            mode,
        )
        .unwrap()
        .with_options(PairOptions::default().with_records(records))
    };
    let backup = SyncMode::Backup { source: Side::Left };
    let mirror = SyncMode::Mirror {
        source: Side::Right,
    };
    for (mode, records, left, right) in [
        (
            SyncMode::Sync,
            foldover_types::FolderRecords::Both,
            StatTrust::Read,
            StatTrust::Read,
        ),
        (
            backup,
            foldover_types::FolderRecords::Both,
            StatTrust::Read,
            StatTrust::Reuse,
        ),
        (
            backup,
            foldover_types::FolderRecords::SourceOnly,
            StatTrust::Read,
            StatTrust::Read,
        ),
        (
            mirror,
            foldover_types::FolderRecords::Both,
            StatTrust::Reuse,
            StatTrust::Read,
        ),
    ] {
        let draft = draft(mode, records);
        assert_eq!(stat_trust(&draft, Side::Left), left, "{mode:?} {records:?}");
        assert_eq!(
            stat_trust(&draft, Side::Right),
            right,
            "{mode:?} {records:?}"
        );
        // The owner's opt-in covers every folder of the pair.
        let options = draft
            .options()
            .clone()
            .with_remote_stats(RemoteStats::Everywhere);
        let everywhere = draft.with_options(options);
        for side in [Side::Left, Side::Right] {
            assert_eq!(stat_trust(&everywhere, side), StatTrust::Reuse);
        }
    }
}
