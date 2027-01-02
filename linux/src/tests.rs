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

#[track_caller]
fn click(parent: &impl IsA<gtk::Widget>, name: &str) {
    let button = wait(|| {
        find(parent.as_ref(), &|b: &gtk::Button| {
            b.label().as_deref() == Some(name) && b.is_sensitive() && b.is_mapped() && b.width() > 0
        })
    });
    button.emit_clicked();
}

// Every label of a visible button, in the order a window's widget tree
// lists them.
fn button_labels(widget: &gtk::Widget) -> Vec<String> {
    fn visit(widget: &gtk::Widget, labels: &mut Vec<String>) {
        if !widget.is_visible() {
            return;
        }
        if let Ok(button) = widget.clone().downcast::<gtk::Button>()
            && let Some(label) = button.label()
        {
            labels.push(label.to_string());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            visit(&widget, labels);
            child = widget.next_sibling();
        }
    }
    let mut labels = Vec::new();
    visit(widget, &mut labels);
    labels
}

// Whether a button lies inside its parent from left to right and shows
// its whole label, so nothing is cut off by the window.
fn fits(button: &gtk::Button) -> bool {
    let own = button.allocation();
    let label = button
        .child()
        .and_then(|child| child.downcast::<gtk::Label>().ok());
    own.x() >= 0
        && button
            .parent()
            .is_none_or(|parent| own.x() + own.width() <= parent.allocation().width())
        && label.is_none_or(|label| !label.layout().is_ellipsized())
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
    // Copies and archives the plan lists.
    let ready = || {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Previewed { preview } => {
                Some((preview.counts.copies, preview.counts.archives))
            }
            _ => None,
        })
    };
    assert_eq!(wait(ready), (102, 0));
    wait(|| {
        find(ui.detail.as_ref(), &|r: &adw::ActionRow| {
            r.title() == "Notes <draft>.txt"
        })
    });
    // The options for a change are offered in a dialog of their own.
    let options = |name: &str| {
        let tip = format!("Options for {name}");
        wait(|| {
            find(ui.detail.as_ref(), &|b: &gtk::Button| {
                b.tooltip_text().as_deref() == Some(tip.as_str()) && b.is_mapped()
            })
        })
        .emit_clicked();
        wait(|| ui.win.visible_dialog())
    };
    let responses_fit = |dialog: &adw::Dialog, names: &[&str]| {
        assert_eq!(button_labels(dialog.upcast_ref()), names);
        for name in names {
            wait(|| {
                find(dialog.upcast_ref(), &|b: &gtk::Button| {
                    b.label().as_deref() == Some(*name) && b.is_mapped() && fits(b)
                })
            });
        }
    };
    let narrow = |width: i32| {
        ui.win.set_default_size(width, 580);
        wait(|| ((ui.win.width() - width).abs() <= 40).then_some(()));
    };
    // A choice is saved without changing the plan on screen, so preview
    // again and wait for a plan other than the one shown now.
    let shown = || {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Previewed { preview } => Some(preview.review_token.clone()),
            _ => None,
        })
    };
    let preview_again = || {
        let before = shown();
        click(&ui.detail, "Preview");
        wait(|| (shown().as_ref() != before.as_ref()).then_some(()));
    };
    let dialog = options("Notes <draft>.txt");
    responses_fit(&dialog, &["Cancel", "Archive in A", "Skip once"]);
    wait(|| {
        find(dialog.upcast_ref(), &|l: &gtk::Label| {
            l.text()
                .ends_with("The one in folder A goes to its archive.")
        })
    });
    click(&dialog, "Cancel");
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    assert_eq!(ready(), Some((102, 0)));
    // Choosing it for a new file archives that file in A, as the dialog
    // says. The responses fit the narrowest window.
    narrow(380);
    let dialog = options("file-101");
    responses_fit(&dialog, &["Cancel", "Archive in A", "Skip once"]);
    click(&dialog, "Archive in A");
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    narrow(1000);
    preview_again();
    assert_eq!(wait(ready), (101, 1));
    wait(|| {
        find(ui.detail.as_ref(), &|r: &adw::ActionRow| {
            r.title() == "file-101" && r.subtitle().as_deref() == Some("Archive in A")
        })
    });
    click(&ui.detail, "Next");
    click(&ui.detail, "Previous");
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Cancel");
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    assert_eq!(ready(), Some((101, 1)));
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    let archive = wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!(
                    (result.copied, result.archived, result.failure_count),
                    (101, 1, 0)
                );
                Some(result.archive.clone())
            }
            _ => None,
        })
    });
    assert!(!std::path::Path::new(&format!("{dir}/A/file-101")).exists());
    assert!(
        std::path::Path::new(&format!("{dir}/A/.foldover/archive/{archive}/file-101")).exists(),
        "the archived file is kept in A"
    );
    // A file deleted in A but still in B would be archived in B. Keeping
    // B's copy puts it back in A instead.
    std::fs::remove_file(format!("{dir}/A/file-100")).unwrap();
    click(&ui.detail, "Preview");
    let dialog = options("file-100");
    responses_fit(&dialog, &["Cancel", "Restore to A", "Skip once"]);
    click(&dialog, "Restore to A");
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    preview_again();
    assert_eq!(wait(ready), (1, 0));
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!((result.copied, result.archived), (1, 0));
                Some(())
            }
            _ => None,
        })
    });
    assert!(std::path::Path::new(&format!("{dir}/A/file-100")).exists());
    // A conflict names both versions, and every response fits the narrowest
    // window.
    std::fs::write(format!("{dir}/A/file-99"), "edited in A").unwrap();
    std::fs::write(format!("{dir}/B/file-99"), "edited in B").unwrap();
    narrow(380);
    click(&ui.detail, "Preview");
    assert_eq!(wait(ready), (0, 0));
    let dialog = options("file-99");
    responses_fit(
        &dialog,
        &[
            "Cancel",
            "Keep A’s version",
            "Keep B’s version",
            "Keep both",
            "Skip once",
        ],
    );
    click(&dialog, "Keep A’s version");
    wait(|| ui.win.visible_dialog().is_none().then_some(()));
    narrow(1000);
    preview_again();
    assert_eq!(wait(ready), (1, 0));
    click(&ui.detail, "Sync now");
    let approval = wait(|| ui.win.visible_dialog());
    click(&approval, "Sync now");
    wait(|| {
        ui.snapshot.borrow().as_ref().and_then(|s| match &s.status {
            SyncStatus::Finished { result } => {
                assert_eq!((result.copied, result.failure_count), (1, 0));
                Some(())
            }
            _ => None,
        })
    });
    assert_eq!(
        std::fs::read_to_string(format!("{dir}/B/file-99")).unwrap(),
        "edited in A"
    );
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
    assert_eq!(wait(ready), (0, 0));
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
