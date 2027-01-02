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
    ui.win.close();
}

#[test]
fn paths_remain_unambiguous() {
    assert_ne!(path(b"/work/a\n"), path(b"/work/a\\n"));
    assert_ne!(path(b"/work/\xff"), path(b"/work/\\xff"));
    assert_eq!(path("A&B/ä".as_bytes()), "A&B/ä");
}

fn away(error: std::io::ErrorKind) -> agent::Error {
    agent::Error::Io(std::io::Error::from(error))
}

#[test]
fn a_window_newer_than_the_agent_offers_a_restart() {
    let page = AgentProblem::Versions {
        agent: Some("0.0.1".into()),
    }
    .page();
    assert_eq!(
        page.title,
        "Foldover was updated. Restart the agent to finish the update."
    );
    assert_eq!(
        page.action,
        can_start_agent().then_some(AgentAction::Restart)
    );
    assert!(
        page.description.starts_with(&format!(
            "This window is version {} and the background agent runs 0.0.1.",
            agent::version()
        )),
        "{}",
        page.description
    );
    // A restart interrupts a sync, and says so.
    assert_eq!(
        page.description.contains("stops and resumes"),
        can_start_agent()
    );
}

#[test]
fn a_window_older_than_the_agent_asks_to_be_reopened() {
    let page = AgentProblem::Versions {
        agent: Some("99.0.0".into()),
    }
    .page();
    assert_eq!(
        page.title,
        "Foldover was updated. Close this window and open it again."
    );
    // Restarting cannot help, so nothing offers it.
    assert_eq!(page.action, None);
    assert!(
        page.description
            .contains("Close Foldover and open it again to finish the update.")
    );
}

#[test]
fn an_agent_that_would_not_say_its_version_still_offers_a_restart() {
    let page = AgentProblem::Versions { agent: None }.page();
    assert!(page.description.contains("runs another version."));
    assert_eq!(
        page.action,
        can_start_agent().then_some(AgentAction::Restart)
    );
}

#[test]
fn a_busy_agent_is_not_mistaken_for_a_missing_one() {
    assert_eq!(AgentProblem::Slow.page().action, None);
    assert!(AgentProblem::Slow.page().title.contains("Trying again"));
    let missing = AgentProblem::Away.page();
    assert_eq!(missing.title, "The background agent is unavailable.");
    assert_eq!(
        missing.action,
        can_start_agent().then_some(AgentAction::Start)
    );
    let other = AgentProblem::Other("Folder B. No space left on device".into()).page();
    assert!(
        other
            .description
            .starts_with("Folder B. No space left on device\n\n")
    );
}

#[test]
fn versions_order_by_their_numbers_not_their_text() {
    assert!(version_numbers("0.3.10") > version_numbers("0.3.9"));
    assert_eq!(version_numbers("0.3.1"), Some(vec![0, 3, 1]));
    for text in ["0.3.x", "preview", ""] {
        assert_eq!(version_numbers(text), None, "{text}");
    }
    assert_eq!(left_behind(Some("0.0.1")), Behind::Agent);
    assert_eq!(left_behind(Some("99.0.0")), Behind::Window);
    assert_eq!(left_behind(Some("preview")), Behind::Unknown);
    assert_eq!(left_behind(None), Behind::Unknown);
}

#[test]
fn errors_are_worded_for_the_person() {
    assert_eq!(
        explain(agent::Error::Timeout),
        "The agent took too long to reply. Refresh before retrying. Your last request may still finish."
    );
    assert_eq!(
        explain(away(std::io::ErrorKind::ConnectionRefused)),
        "The background agent is unavailable."
    );
    assert_eq!(
        explain(away(std::io::ErrorKind::PermissionDenied)),
        "Agent I/O: permission denied"
    );
}

/// What needs no socket: which problem each error names.
#[test]
fn errors_name_their_problem() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    assert_eq!(
        runtime.block_on(AgentProblem::of(agent::Error::Timeout)),
        AgentProblem::Slow
    );
    assert_eq!(
        runtime.block_on(AgentProblem::of(away(std::io::ErrorKind::NotFound))),
        AgentProblem::Away
    );
    assert_eq!(
        runtime.block_on(AgentProblem::of(away(std::io::ErrorKind::PermissionDenied))),
        AgentProblem::Other("Agent I/O: permission denied".into())
    );
}
