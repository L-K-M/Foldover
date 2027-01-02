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

    // Pausing offers a length, and the banner says when the pause ends.
    let paused = || {
        ui.snapshot
            .borrow()
            .as_ref()
            .map(|state| state.automation.paused)
    };
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let hour = 60 * 60 * 1000;
    gio::prelude::ActionGroupExt::activate_action(&ui.win, "pause", Some(&60i32.to_variant()));
    let until = wait(|| {
        let state = ui.snapshot.borrow();
        let automation = state.as_ref()?.automation;
        automation.paused.then_some(automation.until_ms)
    })
    .expect("the pause menu's item sets a timed pause");
    assert!((before + hour - 60_000..=before + hour + 60_000).contains(&until));
    assert!(ui.banner.is_revealed());
    let title = ui.banner.title();
    assert!(
        title.starts_with("Automatic syncs paused for all pairs until "),
        "{title}"
    );
    let resume = wait(|| content_button(&ui.sidebar, "Resume automatic syncs"))
        .downcast::<gtk::Button>()
        .expect("the resume button");
    resume.emit_clicked();
    wait(|| (!paused()?).then(|| assert!(!ui.banner.is_revealed())));
    assert!(
        !runtime
            .block_on(agent::automation_status(&SOCKET))
            .unwrap()
            .paused
    );
    // Resuming offers the menu again, with no pause set behind it.
    wait(|| content_button(&ui.sidebar, "Pause automatic syncs"));
    let status = runtime.block_on(agent::automation_status(&SOCKET)).unwrap();
    assert!(!status.paused && status.until_ms.is_none());
    ui.win.close();
}

/// A button that shows its text in an `adw::ButtonContent` rather than as
/// its own label.
fn content_button(parent: &impl IsA<gtk::Widget>, text: &str) -> Option<gtk::Widget> {
    find(parent.as_ref(), &|widget: &gtk::Widget| {
        (widget.is::<gtk::Button>() || widget.is::<gtk::MenuButton>())
            && widget.width() > 0
            && shows(widget, text)
    })
}

fn shows(widget: &gtk::Widget, text: &str) -> bool {
    if let Some(content) = widget.downcast_ref::<adw::ButtonContent>() {
        return content.label() == text;
    }
    let mut child = widget.first_child();
    while let Some(child_widget) = child {
        if shows(&child_widget, text) {
            return true;
        }
        child = child_widget.next_sibling();
    }
    false
}

#[test]
fn paths_remain_unambiguous() {
    assert_ne!(path(b"/work/a\n"), path(b"/work/a\\n"));
    assert_ne!(path(b"/work/\xff"), path(b"/work/\\xff"));
    assert_eq!(path("A&B/ä".as_bytes()), "A&B/ä");
}
