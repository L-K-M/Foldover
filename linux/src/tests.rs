use super::*;
use std::time::Instant;

#[track_caller]
fn wait<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        while glib::MainContext::default().iteration(false) {}
        if let Some(value) = check() {
            return value;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "Timed out waiting for GTK"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn find<T: IsA<gtk::Widget>>(widget: &gtk::Widget, matches: &impl Fn(&T) -> bool) -> Option<T> {
    if !widget.is_visible() {
        return None;
    }
    if let Ok(obj) = widget.clone().downcast::<T>()
        && matches(&obj)
    {
        return Some(obj);
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        if let Some(found) = find(&w, matches) {
            return Some(found);
        }
        child = w.next_sibling();
    }
    None
}

/// How many visible widgets of one type match.
fn count<T: IsA<gtk::Widget>>(widget: &gtk::Widget, matches: &impl Fn(&T) -> bool) -> usize {
    let mut found = usize::from(
        widget.is_visible()
            && widget
                .clone()
                .downcast::<T>()
                .is_ok_and(|widget| matches(&widget)),
    );
    let mut next = widget.first_child();
    while let Some(child) = next {
        found += count(&child, matches);
        next = child.next_sibling();
    }
    found
}

#[track_caller]
fn click(parent: &impl IsA<gtk::Widget>, name: &str) {
    let button = wait(|| {
        find(parent.as_ref(), &|b: &gtk::Button| {
            b.label().as_deref() == Some(name) && b.is_sensitive() && b.is_mapped() && b.width() > 0
        })
    });
    button.emit_clicked();
}

#[test]
#[ignore = "run linux/smoke.sh with an isolated agent and display"]
fn review_and_sync() {
    let dir = std::env::var("FOLDOVER_GTK_FIXTURE").expect("run linux/smoke.sh");
    assert_eq!(
        std::env::var("XDG_RUNTIME_DIR").unwrap(),
        format!("{dir}/run")
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    adw::init().unwrap();
    gtk::Settings::default()
        .unwrap()
        .set_gtk_enable_animations(false);
    let app = adw::Application::builder()
        .application_id("ch.lkmc.foldover.tests")
        .build();
    app.register(gio::Cancellable::NONE).unwrap();
    let ui = Window::open(&app);
    wait(|| {
        ui.snapshot
            .borrow()
            .as_ref()
            .map(|state| assert!(state.pairs.is_empty()))
    });
    ui.win.set_default_size(380, 580);
    wait(|| (1..=420).contains(&ui.win.width()).then_some(()));
    gio::prelude::ActionGroupExt::activate_action(&ui.win, "devices", None);
    let devices = wait(|| ui.win.visible_dialog());
    wait(|| {
        find(devices.as_ref(), &|b: &gtk::Button| {
            b.label().as_deref() == Some("Start discovery") && b.is_mapped()
        })
    });
    assert!(
        runtime
            .block_on(agent::peer_status(&SOCKET))
            .unwrap()
            .device
            .is_none()
    );
    devices.close();
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    gio::prelude::ActionGroupExt::activate_action(&ui.win, "new", None);
    let form = wait(|| ui.win.visible_dialog());
    let mode = wait(|| find(form.as_ref(), &|s: &adw::ComboRow| s.title() == "Mode"));
    for (index, direction) in [
        (1, "Backup from A to B"),
        (2, "Backup from B to A"),
        (3, "Mirror A to B"),
        (4, "Mirror B to A"),
    ] {
        mode.set_selected(index);
        let selected = wait(|| {
            find(mode.as_ref(), &|label: &gtk::Label| {
                label.text() == direction && label.width() > 0
            })
        });
        assert!(
            !selected.layout().is_ellipsized(),
            "hidden direction: {direction}"
        );
    }
    mode.set_selected(0);
    ui.win.set_default_size(1000, 700);
    for (field, value) in [
        ("Pair name", "Notes & drafts".to_owned()),
        ("Folder A", format!("{dir}/A")),
        ("Folder B", format!("{dir}/B")),
    ] {
        let entry = wait(|| find(form.as_ref(), &|e: &adw::EntryRow| e.title() == field));
        if field == "Folder B" {
            entry.set_text("sftp://server/~/Notes");
            let warning = find(form.as_ref(), &|label: &gtk::Label| {
                label.text().contains("trusted server")
            });
            assert!(
                warning.is_some(),
                "show SFTP limits before contacting the server"
            );
        }
        entry.set_text(&value);
    }
    let schedule = wait(|| find(form.as_ref(), &|s: &adw::ComboRow| s.title() == "Schedule"));
    schedule.set_selected(3);
    let time = wait(|| {
        find(form.as_ref(), &|e: &adw::EntryRow| {
            e.title() == "Local time (HH:MM)"
        })
    });
    time.set_text("24:00");
    click(&form, "Save");
    assert!(ui.selected.get().is_none());
    assert_eq!(time.text(), "24:00");
    schedule.set_selected(0);
    click(&form, "Save");
    wait(|| ui.selected.get());
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    click(&ui.detail, "Preview");
    let ready = || {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Previewed { preview } => Some(preview.counts.copies),
            _ => None,
        })
    };
    assert_eq!(wait(ready), 102);
    wait(|| {
        find(ui.detail.as_ref(), &|r: &adw::ActionRow| {
            r.title() == "Notes <draft>.txt"
        })
    });
    click(&ui.detail, "Next");
    click(&ui.detail, "Previous");
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Cancel");
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    assert_eq!(ready(), Some(102));
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!((result.copied, result.failure_count), (102, 0));
                Some(())
            }
            _ => None,
        })
    });
    // A sync that archived a file links to those files, from its result and
    // from its history.
    std::fs::remove_file(format!("{dir}/A/file-100")).unwrap();
    click(&ui.detail, "Preview");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Previewed { preview } => (preview.counts.archives == 1).then_some(()),
            _ => None,
        })
    });
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => (result.archived == 1).then_some(()),
            _ => None,
        })
    });
    let file_in_the_archive = |dialog: &adw::Dialog| {
        wait(|| {
            find(dialog.upcast_ref(), &|row: &adw::ActionRow| {
                row.title() == "file-100" && row.is_mapped()
            })
        });
    };
    click(&ui.detail, "View archived files");
    let archived = wait(|| ui.win.visible_dialog());
    wait(|| {
        find(archived.upcast_ref(), &|label: &gtk::Label| {
            label.text() == "Archived files in folder B" && label.is_mapped()
        })
    });
    file_in_the_archive(&archived);
    archived.close();
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    wait(|| {
        find(ui.tools.as_ref(), &|button: &gtk::Button| {
            button.tooltip_text().as_deref() == Some("Sync history")
                && button.is_mapped()
                && button.is_sensitive()
        })
    })
    .emit_clicked();
    let history = wait(|| ui.win.visible_dialog());
    wait(|| {
        find(history.upcast_ref(), &|button: &gtk::Button| {
            button.label().as_deref() == Some("Archived files") && button.is_mapped()
        })
    })
    .emit_clicked();
    let archived = wait(|| ui.win.visible_dialog().filter(|dialog| *dialog != history));
    file_in_the_archive(&archived);
    archived.close();
    history.close();
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    // A sync that only replaced a file archived its earlier version too.
    // Its result links to that file although nothing was removed.
    std::fs::write(format!("{dir}/A/file-1"), b"second version").unwrap();
    click(&ui.detail, "Preview");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Previewed { preview } => (preview.counts.copies == 1).then_some(()),
            _ => None,
        })
    });
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!(
                    (result.copied, result.archived, result.archived_in),
                    (1, 0, agent::SideCounts { left: 0, right: 1 })
                );
                Some(())
            }
            _ => None,
        })
    });
    click(&ui.detail, "View archived files");
    let archived = wait(|| ui.win.visible_dialog());
    wait(|| {
        find(archived.upcast_ref(), &|label: &gtk::Label| {
            label.text() == "Archived files in folder B" && label.is_mapped()
        })
    });
    wait(|| {
        find(archived.upcast_ref(), &|row: &adw::ActionRow| {
            row.title() == "file-1" && row.is_mapped()
        })
    });
    archived.close();
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    // Files replaced in both folders are archived in both, so the result
    // offers either folder.
    std::fs::write(format!("{dir}/A/file-2"), b"edited in A").unwrap();
    std::fs::write(format!("{dir}/B/file-3"), b"edited in B").unwrap();
    click(&ui.detail, "Preview");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Previewed { preview } => (preview.counts.copies == 2).then_some(()),
            _ => None,
        })
    });
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!(result.archived_in, agent::SideCounts { left: 1, right: 1 });
                Some(())
            }
            _ => None,
        })
    });
    click(&ui.detail, "View archived files");
    let chooser = wait(|| ui.win.visible_dialog());
    let folder = |name: &str| {
        wait(|| {
            find(chooser.upcast_ref(), &|row: &adw::ActionRow| {
                row.title() == name && row.is_mapped()
            })
        })
    };
    folder("Archived files in folder A");
    click(&folder("Archived files in folder B"), "View files");
    let files = wait(|| ui.win.visible_dialog().filter(|dialog| *dialog != chooser));
    wait(|| {
        find(files.upcast_ref(), &|row: &adw::ActionRow| {
            row.title() == "file-2" && row.is_mapped()
        })
    });
    files.close();
    wait(|| {
        ui.win
            .visible_dialog()
            .is_some_and(|dialog| dialog == chooser)
            .then_some(())
    });
    chooser.close();
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    // History links the three runs that left files in an archive, not the
    // first sync, and counts the replaced version as archived.
    wait(|| {
        find(ui.tools.as_ref(), &|button: &gtk::Button| {
            button.tooltip_text().as_deref() == Some("Sync history")
                && button.is_mapped()
                && button.is_sensitive()
        })
    })
    .emit_clicked();
    let history = wait(|| ui.win.visible_dialog());
    wait(|| {
        find(history.upcast_ref(), &|button: &gtk::Button| {
            button.label().as_deref() == Some("Archived files") && button.is_mapped()
        })
    });
    wait(|| {
        let linked = count(history.upcast_ref(), &|button: &gtk::Button| {
            button.label().as_deref() == Some("Archived files") && button.is_mapped()
        });
        let rows = count(history.upcast_ref(), &|row: &adw::ActionRow| {
            row.is_mapped()
        });
        (linked == 3 && rows == 4).then_some(())
    });
    assert!(
        find(history.upcast_ref(), &|row: &adw::ActionRow| {
            row.subtitle()
                .is_some_and(|text| text.contains("1 archived · 0 recovered"))
        })
        .is_some(),
        "count the replaced version as archived"
    );
    history.close();
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    let root =
        |name: &str| agent::PairRoot::from_bytes(format!("{dir}/{name}").into_bytes()).unwrap();
    let draft = agent::PairDraft::new("Second".into(), root("C"), root("D"), agent::SyncMode::Sync)
        .unwrap();
    let second = runtime
        .block_on(agent::create_pair(&SOCKET, &draft))
        .unwrap();
    ui.refresh(None);
    let sidebar = wait(|| {
        find(ui.sidebar.as_ref(), &|list: &gtk::ListBox| {
            list.row_at_index(1).is_some()
        })
    });
    let row = sidebar.row_at_index(1).unwrap();
    assert!(
        row.is_activatable(),
        "reopen a selected pair in a narrow window"
    );
    sidebar.select_row(Some(&row));
    assert_eq!(ui.selected.get(), Some(second.config.id()));
    wait(|| (ui.title.title() == "Second").then_some(()));
    assert!(row.is_focus(), "arrow keys should keep navigating pairs");
    click(&ui.detail, "Preview");
    assert_eq!(wait(ready), 0);
    // A completed first sync records the folder identities. Even a pair
    // of empty folders needs that step before it can run unattended.
    assert!(
        find(ui.detail.as_ref(), &|b: &gtk::Button| {
            b.label().as_deref() == Some("Sync now")
        })
        .is_some(),
        "An empty first preview still needs approval"
    );
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!((result.copied, result.failure_count), (0, 0));
                Some(())
            }
            _ => None,
        })
    });
    ui.win.close();
}

#[test]
fn paths_remain_unambiguous() {
    assert_ne!(path(b"/work/a\n"), path(b"/work/a\\n"));
    assert_ne!(path(b"/work/\xff"), path(b"/work/\\xff"));
    assert_eq!(path("A&B/ä".as_bytes()), "A&B/ä");
}
