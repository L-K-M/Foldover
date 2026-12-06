use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use foldover_types::{Durability, MetadataPolicy, Propagation};

use super::*;
use crate::local::Observation;

const OPTIONS: PairOptions = PairOptions::new(
    MetadataPolicy::new(Propagation::Sync, Propagation::Sync, Propagation::Sync),
    Durability::Standard,
);

struct Pair {
    left_directory: tempfile::TempDir,
    right_directory: tempfile::TempDir,
    left: LocalEndpoint,
    right: LocalEndpoint,
    run: RunScope,
}

fn pair() -> Pair {
    let left_directory = tempfile::tempdir().unwrap();
    let right_directory = tempfile::tempdir().unwrap();
    Pair {
        left: LocalEndpoint::open(left_directory.path()).unwrap(),
        right: LocalEndpoint::open(right_directory.path()).unwrap(),
        left_directory,
        right_directory,
        run: RunScope::new(std::time::UNIX_EPOCH, crate::test_pair(), OPTIONS),
    }
}

fn path(bytes: &[u8]) -> SyncPath {
    SyncPath::try_from(bytes).unwrap()
}

fn proceed() -> ScanControl {
    ScanControl::Continue
}

fn observe(endpoint: &LocalEndpoint) -> Observation {
    endpoint.observe(OPTIONS.metadata(), &mut proceed).unwrap()
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

thread_local! {
    // Exercise the interval after publication and before the advisory observation.
    static AFTER_WRITE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

pub(super) fn after_write() {
    if let Some(edit) = AFTER_WRITE.take() {
        edit();
    }
}

fn check_next_scan(pair: &Pair, file: &SyncPath, stored: Written) {
    let previous: std::collections::BTreeMap<_, _> = stored
        .observed
        .into_iter()
        .map(|entry| (file.clone(), entry))
        .collect();
    let next = pair
        .right
        .observe_from(
            OPTIONS.metadata(),
            &crate::local::Filter::none(),
            &previous,
            &mut proceed,
        )
        .unwrap();
    let actual = observe(&pair.right);
    assert_ne!(actual.entries()[file].version(), stored.version);
    assert_eq!(
        next.entries()[file].version(),
        actual.entries()[file].version()
    );
}

#[test]
fn post_write_scan_sees_permissions_changed_after_placement() {
    let pair = pair();
    let source = pair.left_directory.path().join("file");
    let target = pair.right_directory.path().join("file");
    fs::write(&source, b"copy").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
    fs::File::open(source)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))
        .unwrap();
    let file = path(b"file");
    let left = observe(&pair.left);
    AFTER_WRITE.set(Some(Box::new(move || {
        fs::set_permissions(target, fs::Permissions::from_mode(0o700)).unwrap();
    })));
    let stored = pair
        .right
        .copy_written(
            &pair.left,
            &file,
            &left.entries()[&file],
            Expected::Absent,
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    check_next_scan(&pair, &file, stored);
}

#[test]
fn post_write_scan_sees_same_size_edit_after_metadata_update() {
    let pair = pair();
    let source = pair.left_directory.path().join("file");
    let target = pair.right_directory.path().join("file");
    let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
    fs::write(&source, b"same").unwrap();
    fs::write(&target, b"same").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
    fs::File::open(source)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let file = path(b"file");
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    AFTER_WRITE.set(Some(Box::new(move || {
        fs::write(&target, b"edit").unwrap();
        fs::File::open(target)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    })));
    let stored = pair
        .right
        .update_metadata_written(
            &pair.left,
            &file,
            &left.entries()[&file],
            &right.entries()[&file],
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    check_next_scan(&pair, &file, stored);
}

fn metadata_write_before_edit(
    edit: impl FnOnce(std::path::PathBuf) + 'static,
) -> (Written, EntryVersion) {
    let pair = pair();
    let file = path(b"file");
    let target = pair.right_directory.path().join("file");
    let source = pair.left_directory.path().join("file");
    fs::write(&source, b"same").unwrap();
    fs::write(&target, b"same").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    AFTER_WRITE.set(Some(Box::new(move || edit(target))));
    let stored = pair
        .right
        .update_metadata_written(
            &pair.left,
            &file,
            &left.entries()[&file],
            &right.entries()[&file],
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    (stored, left.entries()[&file].version())
}

#[test]
fn post_write_metadata_does_not_adopt_an_independent_permission_change() {
    let (stored, expected) = metadata_write_before_edit(|target| {
        fs::set_permissions(target, fs::Permissions::from_mode(0o600)).unwrap();
    });
    assert_eq!(stored.version, expected);
    assert!(stored.observed.is_none());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn post_write_metadata_does_not_adopt_an_independent_attribute_change() {
    let (stored, expected) = metadata_write_before_edit(|target| {
        #[cfg(target_os = "linux")]
        let name = "user.ch.lkmc.foldover.test";
        #[cfg(target_os = "macos")]
        let name = "ch.lkmc.foldover.test";
        let handle = fs::File::open(target).unwrap();
        rustix::fs::fsetxattr(&handle, name, b"new tag", rustix::fs::XattrFlags::empty()).unwrap();
    });
    assert_eq!(stored.version, expected);
    assert!(stored.observed.is_none());
}

#[test]
fn post_write_metadata_keeps_the_completed_write_when_the_file_disappears() {
    let (stored, expected) = metadata_write_before_edit(|target| fs::remove_file(target).unwrap());
    assert_eq!(stored.version, expected);
    assert!(stored.observed.is_none());
}

#[test]
fn post_write_metadata_preserves_the_targets_mode_representation() {
    let pair = pair();
    let file = path(b"file");
    let source = pair.left_directory.path().join("file");
    let target = pair.right_directory.path().join("file");
    fs::write(&source, b"same").unwrap();
    fs::write(&target, b"same").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o1755)).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    let stored = pair
        .right
        .update_metadata_written(
            &pair.left,
            &file,
            &left.entries()[&file],
            &right.entries()[&file],
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    assert_ne!(stored.version, left.entries()[&file].version());
    assert_eq!(
        stored.version,
        observe(&pair.right).entries()[&file].version()
    );
    assert!(stored.observed.is_some());
    assert_eq!(names(pair.right_directory.path()), ["file"]);
}

#[test]
fn a_completed_metadata_write_survives_an_unavailable_projection() {
    let pair = pair();
    let file = path(b"file");
    let source = pair.left_directory.path().join("file");
    let target = pair.right_directory.path().join("file");
    fs::write(&source, b"same").unwrap();
    fs::write(&target, b"same").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o1755)).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    // A projection needs the original source metadata, which is now gone.
    AFTER_WRITE.set(Some(Box::new(move || fs::remove_file(source).unwrap())));
    let stored = pair
        .right
        .update_metadata_written(
            &pair.left,
            &file,
            &left.entries()[&file],
            &right.entries()[&file],
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    assert!(stored.observed.is_none());
    assert_eq!(stored.baseline_version(), None);
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
        0o755
    );
}

#[test]
fn run_scopes_started_together_have_distinct_canonical_names() {
    let first = RunScope::new(std::time::UNIX_EPOCH, crate::test_pair(), OPTIONS);
    let second = RunScope::new(std::time::UNIX_EPOCH, crate::test_pair(), OPTIONS);

    assert_ne!(first.name(), second.name());
    for run in [&first, &second] {
        assert_eq!(
            crate::local::archive::parse_run(run.name().as_bytes()),
            Some((std::time::UNIX_EPOCH, Some(crate::test_pair())))
        );
    }
}

#[test]
fn creates_parents_then_files_and_returns_the_stored_version() {
    let pair = pair();
    fs::create_dir(pair.left_directory.path().join("a")).unwrap();
    fs::write(pair.left_directory.path().join("a/file"), b"data").unwrap();
    symlink("file", pair.left_directory.path().join("a/link")).unwrap();
    let left = observe(&pair.left);

    for name in [b"a".as_slice(), b"a/file", b"a/link"] {
        let name = path(name);
        let stored = pair
            .right
            .copy_from(
                &pair.left,
                &name,
                &left.entries()[&name],
                Expected::Absent,
                &pair.run,
                &mut proceed,
            )
            .unwrap();
        assert_eq!(stored.content(), left.entries()[&name].version().content());
    }
    let right = observe(&pair.right);
    assert_eq!(
        right.versions().keys().collect::<Vec<_>>(),
        left.versions().keys().collect::<Vec<_>>()
    );
    for (name, entry) in right.entries() {
        assert_eq!(
            entry.version().content(),
            left.entries()[name].version().content()
        );
    }
    assert_eq!(
        fs::read(pair.right_directory.path().join("a/file")).unwrap(),
        b"data"
    );
}

#[test]
fn replacements_archive_the_previous_version() {
    let pair = pair();
    fs::write(pair.left_directory.path().join("file"), b"new").unwrap();
    fs::write(pair.right_directory.path().join("file"), b"old").unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    let file = path(b"file");

    pair.right
        .copy_from(
            &pair.left,
            &file,
            &left.entries()[&file],
            Expected::Present(&right.entries()[&file]),
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    let target = pair.right_directory.path();
    assert_eq!(fs::read(target.join("file")).unwrap(), b"new");
    assert_eq!(
        fs::read(
            target
                .join(".foldover/archive")
                .join(pair.run.name())
                .join("file")
        )
        .unwrap(),
        b"old"
    );
    assert_eq!(names(target), [".foldover", "file"]);
}

#[test]
fn changes_after_the_preview_stop_the_operation_without_writing() {
    let pair = pair();
    let (source, target) = (pair.left_directory.path(), pair.right_directory.path());
    fs::write(source.join("file"), b"new").unwrap();
    fs::write(target.join("file"), b"old").unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    let file = path(b"file");
    let copy = || {
        pair.right.copy_from(
            &pair.left,
            &file,
            &left.entries()[&file],
            Expected::Present(&right.entries()[&file]),
            &pair.run,
            &mut proceed,
        )
    };

    fs::write(target.join("file"), b"edited on the target").unwrap();
    assert!(matches!(copy(), Err(ApplyError::DestinationChanged(_))));
    assert_eq!(
        fs::read(target.join("file")).unwrap(),
        b"edited on the target"
    );

    fs::write(target.join("file"), b"old").unwrap();
    fs::write(source.join("file"), b"edited on the source").unwrap();
    // The target's rewrite moved its ctime, but its content still matches.
    assert!(matches!(copy(), Err(ApplyError::SourceChanged(_))));
    assert_eq!(fs::read(target.join("file")).unwrap(), b"old");

    // A create never replaces something that appeared since the preview.
    fs::write(source.join("new"), b"data").unwrap();
    let left = observe(&pair.left);
    fs::write(target.join("new"), b"appeared").unwrap();
    let new = path(b"new");
    assert!(matches!(
        pair.right.copy_from(
            &pair.left,
            &new,
            &left.entries()[&new],
            Expected::Absent,
            &pair.run,
            &mut proceed,
        ),
        Err(ApplyError::DestinationChanged(_))
    ));
    assert_eq!(fs::read(target.join("new")).unwrap(), b"appeared");
    assert!(!target.join(".foldover").exists());
}

#[test]
fn metadata_updates_leave_content_and_return_the_stored_version() {
    let pair = pair();
    let (source, target) = (pair.left_directory.path(), pair.right_directory.path());
    fs::write(source.join("file"), b"same").unwrap();
    fs::write(target.join("file"), b"same").unwrap();
    fs::set_permissions(source.join("file"), fs::Permissions::from_mode(0o600)).unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));
    let file = path(b"file");

    let stored = pair
        .right
        .update_metadata_from(
            &pair.left,
            &file,
            &left.entries()[&file],
            &right.entries()[&file],
            &pair.run,
            &mut proceed,
        )
        .unwrap();
    assert_eq!(
        fs::metadata(target.join("file"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(stored, observe(&pair.right).entries()[&file].version());
    assert_eq!(
        stored.metadata(),
        left.entries()[&file].version().metadata()
    );
}

#[test]
fn removals_archive_files_and_remove_only_empty_folders() {
    let pair = pair();
    let target = pair.right_directory.path();
    fs::create_dir(target.join("folder")).unwrap();
    fs::write(target.join("folder/file"), b"data").unwrap();
    let right = observe(&pair.right);
    let (folder, file) = (path(b"folder"), path(b"folder/file"));

    fs::write(target.join("folder/late"), b"").unwrap();
    pair.right
        .remove(&file, &right.entries()[&file], &pair.run, &mut proceed)
        .unwrap();
    assert!(matches!(
        pair.right
            .remove(&folder, &right.entries()[&folder], &pair.run, &mut proceed),
        Err(ApplyError::NotEmpty(_))
    ));
    assert_eq!(
        fs::read(
            target
                .join(".foldover/archive")
                .join(pair.run.name())
                .join("folder/file")
        )
        .unwrap(),
        b"data"
    );

    fs::remove_file(target.join("folder/late")).unwrap();
    let right = observe(&pair.right);
    pair.right
        .remove(&folder, &right.entries()[&folder], &pair.run, &mut proceed)
        .unwrap();
    assert_eq!(names(target), [".foldover"]);
}

#[test]
fn leftover_temporaries_are_reported_and_archived_not_deleted() {
    let pair = pair();
    let target = pair.right_directory.path();
    fs::create_dir(target.join("folder")).unwrap();
    fs::write(target.join("folder/.foldover-tmp-0123"), b"displaced").unwrap();
    let right = observe(&pair.right);
    let leftover = path(b"folder/.foldover-tmp-0123");
    assert_eq!(right.leftovers(), std::slice::from_ref(&leftover));
    assert!(!right.entries().contains_key(&leftover));

    pair.right.recover_leftover(&leftover, &pair.run).unwrap();
    assert_eq!(
        fs::read(
            target
                .join(".foldover/archive")
                .join(pair.run.name())
                .join("folder/.foldover-tmp-0123")
        )
        .unwrap(),
        b"displaced"
    );
    assert!(observe(&pair.right).leftovers().is_empty());
}

#[test]
fn settled_fingerprints_still_catch_rewrites_that_restore_size_and_mtime() {
    let pair = pair();
    let target = pair.right_directory.path().join("file");
    fs::write(pair.left_directory.path().join("file"), b"new").unwrap();
    fs::write(&target, b"old").unwrap();
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    let handle = fs::File::options().write(true).open(&target).unwrap();
    handle.set_modified(past).unwrap();
    let (left, right) = (observe(&pair.left), observe(&pair.right));

    let file = path(b"file");
    // The edit keeps the size and the modification time, so only the stat key
    // can tell it apart from the destination the plan was made for.
    crate::local::settled_stat(&pair.right, &file, || {
        fs::write(&target, b"odd").unwrap();
        handle.set_modified(past).unwrap();
    });
    assert!(matches!(
        pair.right.copy_from(
            &pair.left,
            &file,
            &left.entries()[&file],
            Expected::Present(&right.entries()[&file]),
            &pair.run,
            &mut proceed,
        ),
        Err(ApplyError::DestinationChanged(_))
    ));
    assert_eq!(fs::read(&target).unwrap(), b"odd");
}

/// A root may hold the agent's state directory: writes at or below it
/// are refused, and so is removing, replacing or renaming a folder that
/// holds it. Scans leave the subtree out entirely.
#[test]
fn the_state_directory_and_its_ancestors_are_never_changed() {
    let pair = pair();
    let home = pair.right_directory.path();
    let state = home.join("Library/Application Support/Foldover");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("pairs.sqlite"), b"records").unwrap();
    fs::write(home.join("mine.txt"), b"mine").unwrap();
    fs::write(home.join("Library/Application Support/other.txt"), b"other").unwrap();
    let protected = LocalEndpoint::open_protecting(home, Some(&state)).unwrap();
    let observed = observe(&protected);

    // The state directory never appears in an observation: it cannot be
    // planned against, and nothing planned takes it for deleted.
    let prefix = b"Library/Application Support/Foldover";
    assert!(!observed.entries().keys().any(|path| {
        path.as_bytes() == prefix
            || path
                .as_bytes()
                .starts_with(b"Library/Application Support/Foldover/")
    }));
    assert!(observed.entries().contains_key(&path(b"Library")));

    let entry = ObservedEntry::for_tests(
        EntryVersion::new(
            foldover_types::EntryContent::Directory,
            foldover_types::Digest::from_bytes([1; foldover_types::Digest::BYTE_LEN]),
        ),
        0,
    );
    let file = path(b"Library/Application Support/Foldover/pairs.sqlite");
    let support = path(b"Library/Application Support");
    let library = path(b"Library");
    let state_dir = path(prefix);

    // Reads of the state directory and its contents are refused.
    for inside in [&file, &state_dir] {
        assert!(matches!(
            protected.entry_at(inside).map(|_| ()),
            Err(ScanError::ProtectedPath(_))
        ));
    }

    // So are removals, copies, moves and metadata writes at or below it,
    // and removing or moving an ancestor that holds it.
    for target in [&file, &state_dir, &support, &library] {
        assert!(matches!(
            protected.remove(target, &entry, &pair.run, &mut proceed),
            Err(ApplyError::Scan(ScanError::ProtectedPath(_)))
        ));
        assert!(matches!(
            protected.move_entry(target, &entry, &path(b"moved"), &pair.run, &mut proceed,),
            Err(ApplyError::Scan(ScanError::ProtectedPath(_)))
        ));
    }
    assert!(matches!(
        protected.copy_from(
            &pair.left,
            &file,
            &entry,
            Expected::Absent,
            &pair.run,
            &mut proceed,
        ),
        Err(ApplyError::Scan(ScanError::ProtectedPath(_)))
    ));
    assert!(matches!(
        protected.move_entry(&path(b"mine.txt"), &entry, &file, &pair.run, &mut proceed,),
        Err(ApplyError::Scan(ScanError::ProtectedPath(_)))
    ));
    assert!(matches!(
        protected.update_metadata_from(&pair.left, &file, &entry, &entry, &pair.run, &mut proceed,),
        Err(ApplyError::Scan(ScanError::ProtectedPath(_)))
    ));

    // Everything outside it still works — including a file next to the
    // state directory, whose ancestors hold state without sheltering the
    // write.
    let mine = path(b"mine.txt");
    let kept = protected.entry_at(&mine).unwrap().unwrap();
    protected
        .remove(&mine, &observed.entries()[&mine], &pair.run, &mut proceed)
        .unwrap();
    assert!(!home.join("mine.txt").exists());
    let other = path(b"Library/Application Support/other.txt");
    protected
        .remove(&other, &observed.entries()[&other], &pair.run, &mut proceed)
        .unwrap();
    assert!(!home.join("Library/Application Support/other.txt").exists());
    assert_eq!(fs::read(state.join("pairs.sqlite")).unwrap(), b"records");
    drop(kept);
}

/// The protected subtree is computed on canonical paths: a root reached
/// through a symlink still leaves the state directory out.
#[test]
fn an_aliased_root_still_protects_the_state_directory() {
    let pair = pair();
    let home = pair.right_directory.path();
    let state = home.join("Library/Application Support/Foldover");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("pairs.sqlite"), b"records").unwrap();
    fs::write(home.join("mine.txt"), b"mine").unwrap();
    let outside = tempfile::tempdir().unwrap();
    let alias = outside.path().join("alias");
    symlink(home, &alias).unwrap();

    let protected = LocalEndpoint::open_protecting(&alias, Some(&state)).unwrap();
    let observed = observe(&protected);
    assert!(!observed.entries().keys().any(|path| {
        path.as_bytes()
            .starts_with(b"Library/Application Support/Foldover")
    }));
    assert!(matches!(
        protected
            .entry_at(&path(b"Library/Application Support/Foldover/pairs.sqlite"))
            .map(|_| ()),
        Err(ScanError::ProtectedPath(_))
    ));
}

#[test]
fn moved_state_is_protected_under_its_new_spelling() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let state = home.join("Library/Application Support/Foldover");
    fs::create_dir_all(state.join("inside")).unwrap();
    fs::write(state.join("inside/records"), b"private").unwrap();
    fs::create_dir(home.join("Documents")).unwrap();
    let protected = LocalEndpoint::open_protecting(home, Some(&state)).unwrap();
    let documents = path(b"Documents");
    protected.guarded_subtree(&documents).unwrap();

    fs::rename(&state, home.join("Documents/relocated")).unwrap();

    assert!(matches!(
        protected.guarded_subtree(&documents),
        Err(ScanError::ProtectedPath(_))
    ));
    protected.guarded(&documents).unwrap();
    for inside in [
        b"Documents/relocated".as_slice(),
        b"Documents/relocated/inside/records",
        b"Documents/relocated/new/absent",
    ] {
        assert!(matches!(
            protected.guarded(&path(inside)),
            Err(ScanError::ProtectedPath(_))
        ));
    }
    assert_eq!(
        fs::read(home.join("Documents/relocated/inside/records")).unwrap(),
        b"private"
    );
}

/// A root that is the state directory, or sits inside it, protects every
/// entry; a missing state directory protects nothing.
#[test]
fn a_root_at_or_below_the_state_directory_protects_everything() {
    let pair = pair();
    let home = pair.right_directory.path();
    let state = home.join("state");
    fs::create_dir_all(state.join("inside")).unwrap();
    fs::write(state.join("pairs.sqlite"), b"records").unwrap();
    fs::write(state.join("inside/deep.sqlite"), b"deep").unwrap();

    for (root, inside) in [
        (state.clone(), path(b"pairs.sqlite")),
        (state.join("inside"), path(b"deep.sqlite")),
    ] {
        let endpoint = LocalEndpoint::open_protecting(&root, Some(&state)).unwrap();
        assert!(observe(&endpoint).entries().is_empty());
        assert!(matches!(
            endpoint.entry_at(&inside).map(|_| ()),
            Err(ScanError::ProtectedPath(_))
        ));
    }

    // A state directory that does not exist has nothing to protect.
    let gone = home.join("gone");
    let endpoint = LocalEndpoint::open_protecting(home, Some(&gone)).unwrap();
    assert!(!observe(&endpoint).entries().is_empty());
}
