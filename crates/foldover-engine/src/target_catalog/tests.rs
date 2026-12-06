use crate::PreviousStop::Unclean;
use std::fs;
use std::os::unix::ffi::OsStrExt;

use super::*;
use crate::{Engine, StateLocation};
use foldover_state::{BaseUpdate, JournalAction, JournalEntry};
use foldover_types::{
    BaselineEntry, Digest, EndpointId, EntryContent, EntryVersion, LocalRoot, PairDraft, PairId,
    SyncPath,
};

const FOLDERS: [EndpointId; 2] = [
    EndpointId::from_bytes([5; 16]),
    EndpointId::from_bytes([8; 16]),
];

struct Fixture {
    _state: tempfile::TempDir,
    _source: tempfile::TempDir,
    target: tempfile::TempDir,
    engine: Engine,
    pair: PairId,
}
fn fixture() -> Fixture {
    let state = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(&StateLocation::Directory(state.path().join("state"))).unwrap();
    let root = |path: &std::path::Path| {
        LocalRoot::from_bytes(path.as_os_str().as_bytes().to_vec()).unwrap()
    };
    let pair = engine
        .create_pair(
            &PairDraft::new(
                "Backup".into(),
                root(source.path()),
                root(target.path()),
                SyncMode::Backup { source: Side::Left },
            )
            .unwrap(),
        )
        .unwrap();
    Fixture {
        _state: state,
        _source: source,
        target,
        engine,
        pair: pair.id(),
    }
}
fn path(value: &[u8]) -> SyncPath {
    SyncPath::try_from(value).unwrap()
}
fn version() -> EntryVersion {
    EntryVersion::new(
        EntryContent::File(Digest::from_bytes([2; 32])),
        Digest::from_bytes([3; 32]),
    )
}
fn baseline() -> BaselineEntry {
    BaselineEntry::new(version(), version()).unwrap()
}
fn journal(seq: u64) -> JournalEntry {
    JournalEntry {
        seq,
        path: path(b"file"),
        side: Side::Right,
        action: JournalAction::Create(version()),
        before: None,
        moved_from: None,
    }
}

fn migrate(fixture: &mut Fixture) -> TargetRun {
    fixture.engine.begin_target_catalog(fixture.pair).unwrap();
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let mut target = TargetRun::open(&pending, &mut || ScanControl::Continue)
        .unwrap()
        .unwrap();
    target
        .decode(pending, &mut || ScanControl::Continue)
        .unwrap();
    target
        .acknowledge(&mut |expected, next, spent, effect| {
            fixture.engine.acknowledge_target_catalog(
                fixture.pair,
                1,
                expected,
                next,
                spent,
                effect,
            )
        })
        .unwrap();
    target
}

#[test]
fn migration_retains_base_and_undo_then_removes_local_bulk_rows() {
    let mut fixture = fixture();
    fixture
        .engine
        .commit_run(
            fixture.pair,
            1,
            Commit::Base {
                identities: FOLDERS,
                observed: &[],
                forgotten: &[],
                run: "legacy-run",
                updates: &[BaseUpdate::Record(path(b"file"), baseline())],
                journal: &[journal(7)],
            },
        )
        .unwrap();
    let expected = fixture.engine.journal(fixture.pair).unwrap().unwrap();
    assert_eq!(expected.runs[0].identities, Some(FOLDERS));
    let target = migrate(&mut fixture);
    assert_eq!(target.journal().unwrap().unwrap(), expected);
    assert_eq!(
        target.journal().unwrap().unwrap().runs[0].entries,
        [journal(7)]
    );
    while fixture
        .engine
        .purge_target_catalog_rows(fixture.pair, 1)
        .unwrap()
        == crate::Purge::Pending
    {}
    assert!(fixture.engine.journal(fixture.pair).unwrap().is_none());
    assert!(
        fixture.engine.run_inputs(fixture.pair).is_err(),
        "cannot silently read the emptied local baseline"
    );
    let checkpoint = target.catalog.checkpoint.clone();
    drop(target);
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let reopened = TargetRun::open(&pending, &mut || ScanControl::Continue)
        .unwrap()
        .unwrap();
    assert_eq!(reopened.catalog.checkpoint, checkpoint);
    let mut rows = Vec::new();
    reopened
        .catalog
        .visit_base(&reopened.store, &mut |p, b| rows.push((p, b)))
        .unwrap();
    assert_eq!(rows, [(path(b"file"), baseline())]);
    assert_eq!(reopened.journal().unwrap().unwrap(), expected);
}

#[test]
fn opening_a_preview_preserves_a_replacement_target() {
    let mut fixture = fixture();
    fixture
        .engine
        .commit_run(
            fixture.pair,
            1,
            Commit::Identities {
                left: FOLDERS[0],
                right: FOLDERS[1],
            },
        )
        .unwrap();
    fixture.engine.begin_target_catalog(fixture.pair).unwrap();
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let directory = fixture.target.path();
    assert!(fs::read_dir(directory).unwrap().next().is_none());

    let reject = || {
        let result = TargetRun::open(&pending, &mut || ScanControl::Continue);
        assert!(result.err().unwrap().to_string().contains("replaced"));
    };
    reject();
    assert!(
        fs::read_dir(directory).unwrap().next().is_none(),
        "preview created files on an empty replacement disk"
    );

    let endpoint = foldover_endpoint::LocalEndpoint::open(directory).unwrap();
    let other = endpoint
        .ensure_identity(foldover_types::Durability::Standard)
        .unwrap();
    assert_ne!(other, FOLDERS[1]);
    reject();
    assert_eq!(endpoint.identity().unwrap(), Some(other));
    assert!(
        !directory.join(".foldover/state").exists(),
        "preview initialized a catalog on another known disk"
    );
}

#[test]
fn a_published_catalog_requires_an_existing_identity_before_the_first_sync() {
    let mut fixture = fixture();
    drop(migrate(&mut fixture));
    assert!(!fixture.engine.first_synced(fixture.pair).unwrap());
    let directory = fixture.target.path();
    fs::rename(directory, fixture._state.path().join("original-target")).unwrap();
    fs::create_dir(directory).unwrap();

    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    assert!(TargetRun::open(&pending, &mut || ScanControl::Continue).is_err());
    assert!(
        fs::read_dir(directory).unwrap().next().is_none(),
        "opening an acknowledged catalog initialized a replacement disk"
    );
}

#[test]
fn catalog_binding_refuses_a_target_swapped_before_content_scan() {
    let mut fixture = fixture();
    let target = migrate(&mut fixture);
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let inputs = target
        .decode(pending, &mut || ScanControl::Continue)
        .unwrap();
    let directory = fixture.target.path();
    fs::rename(directory, fixture._state.path().join("original-target")).unwrap();
    fs::create_dir(directory).unwrap();
    let endpoint = foldover_endpoint::LocalEndpoint::open(directory).unwrap();
    let replacement = endpoint
        .ensure_identity(foldover_types::Durability::Standard)
        .unwrap();
    assert_ne!(replacement, target.files().identity());

    let prepared =
        crate::PairRun::prepare(inputs, &mut || ScanControl::Continue, &crate::NoProgress);
    assert!(matches!(
        prepared,
        Err(crate::RunError::IdentityChanged { side: Side::Right })
    ));
    assert!(!fixture.engine.first_synced(fixture.pair).unwrap());
}

#[test]
fn catalog_binding_refuses_a_target_swapped_before_the_first_write() {
    let mut fixture = fixture();
    fs::write(fixture._source.path().join("file"), b"content").unwrap();
    let target = migrate(&mut fixture);
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let inputs = target
        .decode(pending, &mut || ScanControl::Continue)
        .unwrap();
    let run =
        crate::PairRun::prepare(inputs, &mut || ScanControl::Continue, &crate::NoProgress).unwrap();
    fs::write(
        fixture.target.path().join(".foldover/id"),
        FOLDERS[1].to_string(),
    )
    .unwrap();

    let result = run.execute(
        crate::Approval::default(),
        crate::RunContext::Interactive,
        std::time::SystemTime::now(),
        &mut |_, _| Ok(()),
        &mut || ScanControl::Continue,
        &crate::NoProgress,
    );
    assert!(matches!(
        result,
        Err(crate::RunError::IdentityChanged { side: Side::Right })
    ));
    assert!(!fixture.target.path().join("file").exists());
}

#[test]
fn published_checkpoint_without_local_ack_is_recovered_exactly_once() {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    let old = target.catalog.checkpoint.clone();
    let commit = || Commit::Base {
        identities: FOLDERS,
        observed: &[],
        forgotten: &[],
        run: "run",
        updates: &[],
        journal: &[],
    };
    let mut fail = |_: &Checkpoint, _: &Checkpoint, _: &[SyncPath], _: TargetJournalEffect| {
        Err(Error::StaleRevision)
    };
    assert!(target.commit(commit(), &mut fail).is_err());
    let published = target.catalog.checkpoint.clone();
    assert_eq!(published.generation, old.generation + 1);
    assert!(
        target.commit(commit(), &mut fail).is_err(),
        "executor retries must not publish another successor"
    );
    drop(target);
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let mut target = TargetRun::open(&pending, &mut || ScanControl::Continue)
        .unwrap()
        .unwrap();
    assert_eq!(target.catalog.checkpoint, published);
    target
        .acknowledge(&mut |expected, next, spent, effect| {
            fixture.engine.acknowledge_target_catalog(
                fixture.pair,
                1,
                expected,
                next,
                spent,
                effect,
            )
        })
        .unwrap();
}

fn check_retention_after_manifest_loss(damage: impl FnOnce(&std::path::Path)) {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    let directory = fixture
        .target
        .path()
        .join(".foldover/state")
        .join(fixture.pair.to_string());
    let snapshot = |target: &mut TargetRun, fixture: &mut Fixture, name: &[u8]| {
        let entry = SnapshotEntry {
            path: path(name),
            version: version(),
            fingerprint: vec![1],
        };
        target
            .snapshot(Side::Right, [entry], &mut |old, new, spent, effect| {
                fixture
                    .engine
                    .acknowledge_target_catalog(fixture.pair, 1, old, new, spent, effect)
            })
            .unwrap();
    };
    snapshot(&mut target, &mut fixture, b"previous");
    let previous = directory.join(target.catalog.checkpoint.filename());
    let previous_block = directory.join(&target.catalog.files()[0]);
    snapshot(&mut target, &mut fixture, b"current");
    let current = directory.join(target.catalog.checkpoint.filename());
    let current_block = directory.join(&target.catalog.files()[0]);
    drop(target);
    damage(&previous);

    // Opening and reading the current catalog needs no predecessor. Its lost
    // references make every unrecognized dependency unsafe to collect for now.
    let mut target = migrate(&mut fixture);
    let mut paths = Vec::new();
    target
        .catalog
        .visit_snapshot(&target.store, Side::Right, &mut |row| paths.push(row.path))
        .unwrap();
    assert_eq!(paths, [path(b"current")]);
    target.collect().unwrap();
    assert!(previous_block.exists());

    // The healthy current catalog becomes the next generation's predecessor.
    snapshot(&mut target, &mut fixture, b"next");
    target.collect().unwrap();
    assert!(current.exists() && current_block.exists());
    assert!(
        directory
            .join(target.catalog.checkpoint.filename())
            .exists()
    );
    assert!(!previous_block.exists());
}

#[test]
fn a_corrupt_retention_only_manifest_delays_cleanup_until_the_catalog_advances() {
    check_retention_after_manifest_loss(|manifest| fs::write(manifest, b"damaged").unwrap());
}

#[test]
fn a_missing_retention_only_manifest_delays_cleanup_until_the_catalog_advances() {
    check_retention_after_manifest_loss(|manifest| fs::remove_file(manifest).unwrap());
}

#[test]
fn an_oversized_retention_only_manifest_delays_cleanup_until_the_catalog_advances() {
    check_retention_after_manifest_loss(|manifest| {
        fs::OpenOptions::new()
            .write(true)
            .open(manifest)
            .unwrap()
            .set_len(CHECKPOINT_LIMIT as u64 + 1)
            .unwrap();
    });
}

#[test]
fn retention_only_manifest_reads_propagate_ordinary_io_errors() {
    struct Denied;
    impl BlobStore for Denied {
        fn read(&self, _: &str, _: usize) -> io::Result<Option<Vec<u8>>> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
        fn write_new(&self, _: &str, _: &[u8]) -> io::Result<()> {
            unreachable!("reading the predecessor cannot write")
        }
    }
    let position = Checkpoint {
        epoch: [1; 16],
        generation: 1,
        digest: [3; 32],
    };
    assert_eq!(
        retained_predecessor(&Denied, position).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn damaged_current_or_recoverable_successor_remains_an_error() {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    let directory = fixture
        .target
        .path()
        .join(".foldover/state")
        .join(fixture.pair.to_string());
    let current = directory.join(target.catalog.checkpoint.filename());
    assert!(
        target
            .commit(batch("new", &[journal(0)], FOLDERS), &mut |_, _, _, _| Err(
                Error::StaleRevision
            ))
            .is_err()
    );
    let successor = directory.join(target.catalog.checkpoint.filename());
    drop(target);
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let successor_bytes = fs::read(&successor).unwrap();
    fs::write(&successor, b"corrupt successor").unwrap();
    assert!(TargetRun::open(&pending, &mut || ScanControl::Continue).is_err());
    fs::write(successor, successor_bytes).unwrap();
    fs::write(current, b"corrupt current").unwrap();
    assert!(TargetRun::open(&pending, &mut || ScanControl::Continue).is_err());
}

#[test]
fn lost_acknowledged_manifest_and_block_fail_closed() {
    let mut fixture = fixture();
    fixture
        .engine
        .commit_run(
            fixture.pair,
            1,
            Commit::Base {
                identities: FOLDERS,
                observed: &[],
                forgotten: &[],
                run: "run",
                updates: &[BaseUpdate::Record(path(b"file"), baseline())],
                journal: &[],
            },
        )
        .unwrap();
    let target = migrate(&mut fixture);
    let name = target.catalog.checkpoint.filename();
    let block = target.catalog.base.files()[0].clone();
    let directory = fixture
        .target
        .path()
        .join(format!(".foldover/state/{}", fixture.pair));
    drop(target);
    let bytes = fs::read(directory.join(&name)).unwrap();
    fs::remove_file(directory.join(&name)).unwrap();
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    assert!(TargetRun::open(&pending, &mut || ScanControl::Continue).is_err());
    fs::write(directory.join(&name), bytes).unwrap();
    fs::remove_file(directory.join(block)).unwrap();
    let target = TargetRun::open(&pending, &mut || ScanControl::Continue)
        .unwrap()
        .unwrap();
    assert!(
        target
            .decode(pending, &mut || ScanControl::Continue)
            .is_err()
    );
}

#[test]
fn undo_batches_update_target_base_and_journal_atomically() {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    let mut ack = |expected: &_, next: &_, spent: &[_], effect| {
        fixture
            .engine
            .acknowledge_target_catalog(fixture.pair, 1, expected, next, spent, effect)
    };
    target
        .commit(
            Commit::Base {
                identities: FOLDERS,
                observed: &[],
                forgotten: &[],
                run: "run",
                updates: &[BaseUpdate::Record(path(b"file"), baseline())],
                journal: &[journal(1), journal(2)],
            },
            &mut ack,
        )
        .unwrap();
    target
        .commit(
            Commit::Undid {
                run: "run",
                seqs: &[1],
            },
            &mut ack,
        )
        .unwrap();
    assert_eq!(
        target.journal().unwrap().unwrap().runs[0].entries,
        [journal(2)]
    );
    target
        .commit(
            Commit::Undone {
                updates: &[BaseUpdate::Forget(path(b"file"))],
            },
            &mut ack,
        )
        .unwrap();
    assert!(target.journal().unwrap().is_none());
    let mut count = 0;
    target
        .catalog
        .visit_base(&target.store, &mut |_, _| count += 1)
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn config_reset_uses_new_epoch_and_does_not_adopt_old_target_state() {
    let mut fixture = fixture();
    let target = migrate(&mut fixture);
    let epoch = target.catalog.checkpoint.epoch;
    drop(target);
    let pair = fixture.engine.pair(fixture.pair).unwrap();
    let draft = PairDraft::new(
        "Mirror".into(),
        pair.draft().left().clone(),
        pair.draft().right().clone(),
        SyncMode::Mirror { source: Side::Left },
    )
    .unwrap();
    fixture.engine.update_pair(fixture.pair, 1, &draft).unwrap();
    fixture.engine.begin_target_catalog(fixture.pair).unwrap();
    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let target = TargetRun::open(&pending, &mut || ScanControl::Continue)
        .unwrap()
        .unwrap();
    assert_ne!(target.catalog.checkpoint.epoch, epoch);
    assert_eq!(target.catalog.checkpoint.generation, 1);
}

#[test]
fn undo_can_finish_more_than_one_table_batch_of_refilled_folders() {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    let mut ack = |expected: &_, next: &_, spent: &[_], effect| {
        fixture
            .engine
            .acknowledge_target_catalog(fixture.pair, 1, expected, next, spent, effect)
    };
    target
        .commit(
            Commit::Base {
                identities: FOLDERS,
                observed: &[],
                forgotten: &[],
                run: "run",
                updates: &[],
                journal: &[journal(1)],
            },
            &mut ack,
        )
        .unwrap();
    let updates: Vec<_> = (0..5000)
        .map(|i| BaseUpdate::Record(path(format!("folder-{i:05}").as_bytes()), baseline()))
        .collect();
    target
        .commit(Commit::Undone { updates: &updates }, &mut ack)
        .unwrap();
    assert!(target.journal().unwrap().is_none());
    let mut count = 0;
    target
        .catalog
        .visit_base(&target.store, &mut |_, _| count += 1)
        .unwrap();
    assert_eq!(count, 5000);
}

/// A successor can reuse the same sequence numbers as its predecessor.
fn batch<'a>(run: &'a str, entries: &'a [JournalEntry], identities: [EndpointId; 2]) -> Commit<'a> {
    Commit::Base {
        run,
        identities,
        journal: entries,
        updates: &[],
        observed: &[],
        forgotten: &[],
    }
}

fn admit(fixture: &mut Fixture, second: u64) {
    fixture
        .engine
        .admit_run(
            fixture.pair,
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(second),
            crate::WritingRun::Manual,
            1,
            crate::Resume::Auto,
        )
        .unwrap();
}

#[test]
fn undo_after_reopening_a_target_uses_commit_order_when_the_clock_moves_back() {
    let prepare = |fixture: &Fixture, target: &TargetRun| {
        let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
        let inputs = target
            .decode(pending, &mut || ScanControl::Continue)
            .unwrap();
        crate::PairRun::prepare(inputs, &mut || ScanControl::Continue, &crate::NoProgress).unwrap()
    };
    let persist = |fixture: &mut Fixture, target: &mut TargetRun, revision, commit: Commit<'_>| {
        if matches!(commit, Commit::Identities { .. }) {
            return fixture.engine.commit_run(fixture.pair, revision, commit);
        }
        target.commit(commit, &mut |old, new, spent, effect| {
            fixture.engine.acknowledge_target_catalog(
                fixture.pair,
                revision,
                old,
                new,
                spent,
                effect,
            )
        })
    };
    let mut fixture = fixture();
    let source_folder = fixture._source.path().join("folder");
    fs::create_dir(&source_folder).unwrap();
    let at = |second| std::time::UNIX_EPOCH + std::time::Duration::from_secs(second);
    for second in [20, 10] {
        let mut target = migrate(&mut fixture);
        admit(&mut fixture, second);
        target.set_journal_continuation(
            fixture
                .engine
                .target_journal_continuation(fixture.pair)
                .unwrap(),
        );
        prepare(&fixture, &target)
            .execute(
                crate::Approval::default(),
                crate::RunContext::Interactive,
                at(second),
                &mut |revision, commit| persist(&mut fixture, &mut target, revision, commit),
                &mut || ScanControl::Continue,
                &crate::NoProgress,
            )
            .unwrap();
        fixture
            .engine
            .end_run(fixture.pair, crate::RunEnd::Kept)
            .unwrap();
        if second == 20 {
            assert!(fixture.target.path().join("folder").is_dir());
            fs::write(source_folder.join("child"), b"child").unwrap();
        }
    }

    assert!(fixture.target.path().join("folder/child").is_file());
    let mut target = migrate(&mut fixture);
    let journal = target.journal().unwrap().unwrap();
    let undo = prepare(&fixture, &target)
        .undo(
            journal,
            at(30),
            &mut |revision, commit| persist(&mut fixture, &mut target, revision, commit),
            &mut || ScanControl::Continue,
        )
        .unwrap();
    assert!(undo.not_undone().is_empty(), "{:?}", undo.not_undone());
    assert_eq!(undo.removed(), 2);
    assert!(!fixture.target.path().join("folder").exists());
}

#[test]
fn migration_retains_all_continued_runs_and_their_folder_identities() {
    let mut fixture = fixture();
    admit(&mut fixture, 1);
    fixture
        .engine
        .commit_run(fixture.pair, 1, batch("first", &[journal(0)], FOLDERS))
        .unwrap();
    fixture
        .engine
        .end_run(fixture.pair, crate::RunEnd::Kept)
        .unwrap();
    admit(&mut fixture, 2);
    let changed = [FOLDERS[0], EndpointId::from_bytes([42; 16])];
    fixture
        .engine
        .commit_run(fixture.pair, 1, batch("second", &[journal(0)], changed))
        .unwrap();
    let expected = fixture.engine.journal(fixture.pair).unwrap().unwrap();
    assert_eq!(expected.runs.len(), 2);
    assert_eq!(expected.runs[0].identities, Some(FOLDERS));
    assert_eq!(expected.runs[1].identities, Some(changed));
    let mut target = migrate(&mut fixture);
    while fixture
        .engine
        .purge_target_catalog_rows(fixture.pair, 1)
        .unwrap()
        == crate::Purge::Pending
    {}
    assert_eq!(target.journal().unwrap().unwrap(), expected);
    target
        .commit(
            Commit::Undid {
                run: "second",
                seqs: &[0],
            },
            &mut |old, new, spent, effect| {
                fixture
                    .engine
                    .acknowledge_target_catalog(fixture.pair, 1, old, new, spent, effect)
            },
        )
        .unwrap();
    assert_eq!(
        target.journal().unwrap().unwrap().runs,
        [expected.runs[0].clone()]
    );
}

#[test]
fn recovery_of_a_written_checkpoint_keeps_the_interrupted_journal_for_its_successor() {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    admit(&mut fixture, 1);
    assert!(
        target
            .commit(batch("first", &[journal(0)], FOLDERS), &mut |_, _, _, _| {
                Err(Error::StaleRevision)
            })
            .is_err()
    );
    drop(target);
    assert_eq!(
        fixture.engine.interrupted_at_start(Unclean).unwrap().len(),
        1
    );
    let mut target = migrate(&mut fixture);
    admit(&mut fixture, 2);
    let continuation = fixture
        .engine
        .target_journal_continuation(fixture.pair)
        .unwrap();
    assert_eq!(continuation, JournalContinuation::Continue);
    target.set_journal_continuation(continuation);
    target
        .commit(
            batch("second", &[journal(0)], FOLDERS),
            &mut |old, new, spent, effect| {
                fixture
                    .engine
                    .acknowledge_target_catalog(fixture.pair, 1, old, new, spent, effect)
            },
        )
        .unwrap();
    let journal = target.journal().unwrap().unwrap();
    assert_eq!(
        journal
            .runs
            .iter()
            .map(|r| r.run.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    fixture
        .engine
        .end_run(fixture.pair, crate::RunEnd::Spent)
        .unwrap();
    admit(&mut fixture, 3);
    let continuation = fixture
        .engine
        .target_journal_continuation(fixture.pair)
        .unwrap();
    assert_eq!(continuation, JournalContinuation::Replace);
    target.set_journal_continuation(continuation);
    target
        .commit(
            batch("third", &journal.runs[0].entries, FOLDERS),
            &mut |old, new, spent, effect| {
                fixture
                    .engine
                    .acknowledge_target_catalog(fixture.pair, 1, old, new, spent, effect)
            },
        )
        .unwrap();
    let replaced = target.journal().unwrap().unwrap();
    assert_eq!(replaced.runs.len(), 1);
    assert_eq!(replaced.runs[0].run, "third");
}

#[test]
fn post_write_observations_and_undo_invalidations_follow_the_target_checkpoint() {
    let mut fixture = fixture();
    let mut target = migrate(&mut fixture);
    let row = |name: &[u8], fingerprint| SnapshotEntry {
        path: path(name),
        version: version(),
        fingerprint: vec![fingerprint],
    };
    let mut ack = |old: &_, new: &_, spent: &[_], effect| {
        fixture
            .engine
            .acknowledge_target_catalog(fixture.pair, 1, old, new, spent, effect)
    };
    target
        .snapshot(Side::Right, [row(b"a", 0), row(b"b", 1)], &mut ack)
        .unwrap();
    target
        .commit(
            Commit::Base {
                run: "first",
                identities: FOLDERS,
                updates: &[],
                journal: &[journal(0)],
                observed: &[(Side::Right, row(b"b", 2))],
                forgotten: &[(Side::Right, path(b"a")), (Side::Right, path(b"b"))],
            },
            &mut ack,
        )
        .unwrap();
    let snapshot = |target: &TargetRun| {
        let mut entries = Vec::new();
        target
            .catalog
            .visit_snapshot(&target.store, Side::Right, &mut |entry| entries.push(entry))
            .unwrap();
        entries
    };
    assert_eq!(snapshot(&target), [row(b"b", 2)]);
    target
        .commit(
            Commit::Undoing {
                updates: &[],
                forgotten: &[(Side::Right, path(b"b"))],
            },
            &mut ack,
        )
        .unwrap();
    drop(target);
    let target = migrate(&mut fixture);
    assert!(snapshot(&target).is_empty());
}

#[test]
fn recovered_inputs_require_the_retained_undo_blocks() {
    let mut fixture = fixture();
    fixture
        .engine
        .commit_run(fixture.pair, 1, batch("prior", &[journal(0)], FOLDERS))
        .unwrap();
    let target = migrate(&mut fixture);
    // Only the journal contains rows, so this is its unique data block.
    let blocks = target.catalog.files();
    assert_eq!(blocks.len(), 1);
    let directory = fixture
        .target
        .path()
        .join(".foldover/state")
        .join(fixture.pair.to_string());
    drop(target);
    fs::remove_file(directory.join(&blocks[0])).unwrap();

    let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
    let target = TargetRun::open(&pending, &mut || ScanControl::Continue)
        .unwrap()
        .unwrap();
    assert!(
        target
            .decode(pending, &mut || ScanControl::Continue)
            .is_err()
    );
    assert!(!target.verified.get());
}

#[test]
fn recovered_inputs_exclude_choices_spent_by_an_unacknowledged_checkpoint() {
    let mut fixture = fixture();
    let file = path(b"file");
    fs::write(fixture._source.path().join("file"), b"source").unwrap();
    let preview = |inputs| {
        crate::PairRun::prepare(inputs, &mut || ScanControl::Continue, &crate::NoProgress)
            .unwrap()
            .preview()
    };
    let original = preview(fixture.engine.run_inputs(fixture.pair).unwrap());
    let row = &original.items()[0];
    assert_eq!(row.path(), &file);
    assert!(matches!(
        row.action(),
        crate::Action::Copy {
            to: Side::Right,
            ..
        }
    ));
    let (left, right) = row.versions();
    let choice = foldover_types::Resolution::new(Side::Right, left, right);
    fixture
        .engine
        .record_resolution(fixture.pair, 1, &file, choice)
        .unwrap();
    let mut target = migrate(&mut fixture);
    // The executor already published the batch spending this choice. Local
    // acknowledgement failed and both files again match the earlier preview.
    let result = target.commit(
        Commit::Base {
            run: "run",
            identities: FOLDERS,
            updates: &[BaseUpdate::Forget(file.clone())],
            journal: &[],
            observed: &[],
            forgotten: &[],
        },
        &mut |_, _, _, _| Err(Error::StaleRevision),
    );
    assert!(result.is_err());
    drop(target);
    let read = |fixture: &Fixture| {
        let pending = fixture.engine.capture_run_inputs(fixture.pair).unwrap();
        let target = TargetRun::open(&pending, &mut || ScanControl::Continue)
            .unwrap()
            .unwrap();
        let inputs = target
            .decode(pending, &mut || ScanControl::Continue)
            .unwrap();
        (target, preview(inputs))
    };
    let (mut target, recovered) = read(&fixture);
    assert_eq!(recovered.items()[0].action(), row.action());
    target
        .acknowledge(&mut |old, new, spent, effect| {
            fixture
                .engine
                .acknowledge_target_catalog(fixture.pair, 1, old, new, spent, effect)
        })
        .unwrap();
    drop(target);

    // A fresh choice made after acknowledgement is still authoritative.
    fixture
        .engine
        .record_resolution(fixture.pair, 1, &file, choice)
        .unwrap();
    let (_target, chosen) = read(&fixture);
    assert_eq!(
        chosen.items()[0].action(),
        crate::Action::Archive { on: Side::Left }
    );
}
