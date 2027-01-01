//! Native desktop client. Only the agent touches the catalog or synced files.

mod devices;
mod editor;
mod history;
mod preview;
mod widgets;

use adw::prelude::*;
use foldover_client::{self as agent, Automation, PairId, PairState, SocketLocation, SyncStatus};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use widgets::*;

fn sandboxed() -> bool {
    std::env::var("FLATPAK_ID").as_deref() == Ok("ch.lkmc.foldover")
}

const SOCKET: SocketLocation = SocketLocation::Default;

fn main() -> glib::ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Cannot start the Foldover client runtime");
    let _guard = runtime.enter();
    let app = adw::Application::builder()
        .application_id("ch.lkmc.foldover")
        .build();
    glib::set_application_name("Foldover");
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
        } else {
            Window::open(app);
        }
    });
    app.set_accels_for_action("win.new", &["<Control>n"]);
    app.set_accels_for_action("win.devices", &["<Control>d"]);
    app.set_accels_for_action("win.refresh", &["<Control>r", "F5"]);
    app.set_accels_for_action("window.close", &["<Control>w", "<Control>q"]);
    app.run()
}

// GTK owns every widget on the main context. Only owned data crosses to
// Tokio, including for potentially slow server checks and archive restores.
async fn call<T: Send + 'static>(
    request: impl Future<Output = Result<T, agent::Error>> + Send + 'static,
) -> Result<T, String> {
    tokio::spawn(request).await.map_err(|e| e.to_string())?.map_err(|error| match error {
        agent::Error::Remote { message, .. } => message,
        agent::Error::Io(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) =>
            "The background agent is unavailable.".into(),
        agent::Error::Timeout => "The agent took too long to reply. Refresh before retrying. Your last request may still finish.".into(),
        other => other.to_string(),
    })
}

#[derive(PartialEq)]
struct Snapshot {
    pairs: Vec<PairState>,
    active: Option<PairId>,
    status: SyncStatus,
    paused: bool,
    safe_mode: Option<agent::SafeMode>,
}

async fn load(selected: Option<PairId>) -> Result<Snapshot, agent::Error> {
    let health = agent::agent_status(&SOCKET).await?;
    let paused = agent::automation_status(&SOCKET).await?.paused;
    let mut pairs = Vec::new();
    let mut after = None;
    loop {
        let page = agent::pairs(&SOCKET, after).await?;
        pairs.extend(page.pairs);
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    pairs.sort_by_cached_key(|pair| pair.config.draft().name().to_lowercase());
    let active = selected
        .filter(|id| pairs.iter().any(|p| p.config.id() == *id))
        .or_else(|| pairs.first().map(|p| p.config.id()));
    let status = match active {
        Some(id) => agent::sync_status(&SOCKET, id).await?,
        None => SyncStatus::Idle,
    };
    Ok(Snapshot {
        pairs,
        active,
        status,
        paused,
        safe_mode: health.safe_mode,
    })
}

struct Window {
    win: adw::ApplicationWindow,
    split: adw::NavigationSplitView,
    sidebar: adw::ToolbarView,
    detail: adw::ToolbarView,
    title: adw::WindowTitle,
    tools: gtk::Box,
    banner: adw::Banner,
    actions: gtk::Box,
    selected: Cell<Option<PairId>>,
    snapshot: RefCell<Option<Snapshot>>,
    progress: RefCell<Option<preview::Progress>>,
    epoch: Cell<u64>,
    busy: Cell<bool>,
}

impl Window {
    fn open(app: &adw::Application) -> Rc<Self> {
        let split = adw::NavigationSplitView::builder()
            .min_sidebar_width(220.)
            .max_sidebar_width(320.)
            .build();
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title("Foldover")
            .default_width(1000)
            .default_height(700)
            .width_request(380)
            .height_request(380)
            .content(&split)
            .build();
        let narrow =
            adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 740sp").unwrap());
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        win.add_breakpoint(narrow);

        let sidebar = adw::ToolbarView::new();
        let bar = adw::HeaderBar::new();
        let new = icon("list-add-symbolic", "New pair (Ctrl+N)");
        new.set_action_name(Some("win.new"));
        bar.pack_start(&new);
        let menu = gio::Menu::new();
        if !sandboxed() {
            menu.append(Some("Devices"), Some("win.devices"));
        }
        menu.append(Some("Refresh"), Some("win.refresh"));
        menu.append(Some("About Foldover"), Some("win.about"));
        bar.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .tooltip_text("Main menu")
                .primary(true)
                .menu_model(&menu)
                .build(),
        );
        sidebar.add_top_bar(&bar);
        split.set_sidebar(Some(&adw::NavigationPage::new(&sidebar, "Foldover")));

        let detail = adw::ToolbarView::new();
        let bar = adw::HeaderBar::new();
        let title = adw::WindowTitle::new("Foldover", "");
        bar.set_title_widget(Some(&title));
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        bar.pack_end(&tools);
        detail.add_top_bar(&bar);
        let banner = adw::Banner::new("");
        banner.set_use_markup(false);
        detail.add_top_bar(&banner);
        let actions = horizontal();
        actions.set_margin_start(18);
        actions.set_margin_end(18);
        actions.set_margin_top(10);
        actions.set_margin_bottom(10);
        detail.add_bottom_bar(
            &adw::Clamp::builder()
                .maximum_size(900)
                .child(&actions)
                .build(),
        );
        split.set_content(Some(&adw::NavigationPage::new(&detail, "Foldover")));

        let ui = Rc::new(Self {
            win,
            split,
            sidebar,
            detail,
            title,
            tools,
            banner,
            actions,
            selected: Cell::default(),
            snapshot: RefCell::default(),
            progress: RefCell::default(),
            epoch: Cell::new(0),
            busy: Cell::new(false),
        });
        ui.action("new", |ui| {
            if ui.snapshot.borrow().is_some() {
                editor::edit(ui, None);
            }
        });
        ui.action("refresh", |ui| ui.refresh(None));
        if !sandboxed() {
            ui.action("devices", devices::show);
        }
        ui.action("about", |ui| {
            adw::AboutDialog::builder()
                .application_name("Foldover")
                .application_icon("ch.lkmc.foldover")
                .version(agent::version())
                .developer_name("Foldover contributors")
                .website("https://github.com/L-K-M/Foldover")
                .issue_url("https://github.com/L-K-M/Foldover/issues")
                .license("Released into the public domain under the Unlicense.")
                .build()
                .present(Some(&ui.win));
        });
        ui.win.present();
        // Keep the controller alive only for the visible window. Background
        // refreshes never replace an open dialog or outrun a user's command.
        glib::spawn_future_local(glib::clone!(
            #[strong]
            ui,
            async move {
                while ui.win.is_visible() {
                    if !ui.busy.get() && ui.win.visible_dialog().is_none() {
                        ui.poll().await;
                    }
                    // Start polling active jobs promptly even when the command
                    // started just after a resting catalog refresh.
                    for _ in 0..14 {
                        glib::timeout_future(Duration::from_millis(350)).await;
                        if ui.working() || !ui.win.is_visible() {
                            break;
                        }
                    }
                }
            }
        ));
        ui
    }

    fn action(self: &Rc<Self>, name: &str, run: impl Fn(&Rc<Self>) + 'static) {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade()
                && !ui.busy.get()
                && ui.win.visible_dialog().is_none()
            {
                run(&ui);
            }
        });
        self.win.add_action(&action);
    }

    fn working(&self) -> bool {
        self.snapshot
            .borrow()
            .as_ref()
            .is_some_and(|s| matches!(s.status, SyncStatus::Working { .. }))
    }

    async fn poll(self: &Rc<Self>) {
        let epoch = self.epoch.get();
        let selected = self.selected.get();
        if let Some(id) = selected
            && self.working()
        {
            let result = call(async move { agent::sync_status(&SOCKET, id).await }).await;
            if epoch != self.epoch.get() {
                return;
            }
            if let Ok(status @ SyncStatus::Working { .. }) = result {
                let changed = {
                    let mut state = self.snapshot.borrow_mut();
                    if let Some(state) = state.as_mut()
                        && status != state.status
                    {
                        state.status = status;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.refresh_working();
                }
                return;
            }
        }
        let result = call(load(selected)).await;
        if epoch == self.epoch.get() {
            self.display(result);
        }
    }

    fn refresh(self: &Rc<Self>, select: Option<PairId>) {
        if let Some(id) = select {
            self.selected.set(Some(id));
            self.split.set_show_content(true);
        }
        self.perform(async { Ok(()) });
    }

    fn perform(self: &Rc<Self>, work: impl Future<Output = Result<(), String>> + 'static) {
        if self.busy.replace(true) {
            return;
        }
        self.epoch.set(self.epoch.get() + 1);
        // Disabling input clears keyboard focus. Keep arrow navigation
        // on the selected pair when its sidebar is still on screen.
        let focus = GtkWindowExt::focus(&self.win).filter(|w| w.is_ancestor(&self.sidebar));
        let content = self.win.content();
        if let Some(content) = &content {
            content.set_sensitive(false);
        }
        glib::spawn_future_local(glib::clone!(
            #[strong(rename_to = ui)]
            self,
            async move {
                let result = work.await;
                ui.display(call(load(ui.selected.get())).await);
                if let Some(content) = content {
                    content.set_sensitive(true);
                }
                if let Some(widget) = focus
                    && !ui.split.is_collapsed()
                    && widget.is_mapped()
                {
                    widget.grab_focus();
                }
                ui.busy.set(false);
                if let Err(message) = result {
                    error(&ui.win, &message);
                }
            }
        ));
    }

    fn display(self: &Rc<Self>, result: Result<Snapshot, String>) {
        let state = match result {
            Ok(state) => state,
            Err(message) => {
                self.snapshot.replace(None);
                self.offline(&message);
                return;
            }
        };
        // Restore the split view after reconnecting. Libadwaita 1.5
        // rejects even the current child if it already has a parent.
        if self.split.parent().is_none() {
            self.win.set_content(Some(&self.split));
        }
        let previous = self.snapshot.borrow();
        let progress_only = previous.as_ref().is_some_and(|old| {
            old.active == state.active
                && old.pairs == state.pairs
                && old.paused == state.paused
                && old.safe_mode == state.safe_mode
                && matches!((&old.status, &state.status),
                    (SyncStatus::Working { job: old_job, pair: old_pair, .. },
                     SyncStatus::Working { job, pair, .. })
                        if old_job == job && old_pair == pair)
        });
        let changed = previous
            .as_ref()
            .is_none_or(|s| s.pairs != state.pairs || s.paused != state.paused);
        if changed {
            self.show_sidebar(&state);
        }
        if progress_only {
            self.update_progress();
        } else if previous.as_ref() != Some(&state) {
            self.selected.set(state.active);
            self.show_pair(&state);
        }
        drop(previous);
        self.snapshot.replace(Some(state));
    }

    fn refresh_working(self: &Rc<Self>) {
        let same_job = {
            let snapshot = self.snapshot.borrow();
            let Some(SyncStatus::Working { job, pair, .. }) = snapshot.as_ref().map(|s| &s.status)
            else {
                return;
            };
            self.progress
                .borrow()
                .as_ref()
                .is_some_and(|progress| progress.job == *job && &progress.pair == pair)
        };
        if same_job {
            self.update_progress();
        } else if let Some(snapshot) = self.snapshot.borrow().as_ref() {
            self.show_pair(snapshot);
        }
    }

    fn update_progress(self: &Rc<Self>) {
        let snapshot = self.snapshot.borrow();
        let Some(status) = snapshot.as_ref().map(|s| &s.status) else {
            return;
        };
        if let Some(progress) = self.progress.borrow_mut().as_mut() {
            progress.update(status);
        }
    }

    fn offline(self: &Rc<Self>, message: &str) {
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        let page = adw::StatusPage::builder().icon_name("network-offline-symbolic")
            .title("Connect to Foldover")
            .description(glib::markup_escape_text(&format!("{message}\n\nStart the agent for this login to manage your folders. Scheduled pairs can sync while the window is closed."))).build();
        let actions = horizontal();
        actions.set_halign(gtk::Align::Center);
        actions.append(&button("Try again", self, |ui| ui.refresh(None)));
        #[cfg(target_os = "linux")]
        if !sandboxed() {
            actions.append(&primary(button("Start agent", self, |ui| {
                ui.perform(async {
                    tokio::task::spawn_blocking(foldover_host::start_user_agent)
                        .await
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())?;
                    // Type=simple can return before the agent has bound its socket.
                    for _ in 0..30 {
                        if call(agent::agent_status(&SOCKET)).await.is_ok() {
                            break;
                        }
                        glib::timeout_future(Duration::from_millis(100)).await;
                    }
                    Ok(())
                });
            })));
        }
        if sandboxed() {
            page.set_description(Some(
                "Close Foldover and open it again to restart the agent.",
            ));
        }
        page.set_child(Some(&actions));
        view.set_content(Some(&page));
        self.win.set_content(Some(&view));
    }

    fn show_sidebar(self: &Rc<Self>, state: &Snapshot) {
        let pane = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Browse);
        list.add_css_class("navigation-sidebar");
        let mut ids = Vec::new();
        for pair in &state.pairs {
            let draft = pair.config.draft();
            let subtitle = if pair.automation == Automation::Paused {
                "Paused"
            } else {
                mode(draft.mode())
            };
            let row = row(draft.name(), subtitle);
            let glyph = if pair.automation == Automation::Paused {
                "media-playback-pause-symbolic"
            } else {
                match draft.mode() {
                    agent::SyncMode::Sync => "view-refresh-symbolic",
                    agent::SyncMode::Backup { .. } => "drive-harddisk-symbolic",
                    agent::SyncMode::Mirror { .. } => "view-mirror-symbolic",
                }
            };
            row.add_prefix(&gtk::Image::from_icon_name(glyph));
            row.set_activatable(true);
            row.set_title_lines(1);
            row.set_tooltip_text(Some(draft.name()));
            list.append(&row);
            if Some(pair.config.id()) == state.active {
                list.select_row(Some(&row));
            }
            ids.push(pair.config.id());
        }
        let weak = Rc::downgrade(self);
        list.connect_row_selected(move |_, row| {
            if let (Some(ui), Some(row)) = (weak.upgrade(), row) {
                row.grab_focus();
                ui.refresh(Some(ids[row.index() as usize]));
            }
        });
        // After navigating back in a narrow window, clicking the current
        // pair activates the row without changing the selection.
        let split = self.split.downgrade();
        list.connect_row_activated(move |_, _| {
            if let Some(split) = split.upgrade() {
                split.set_show_content(true);
            }
        });
        let scroll = scroll(&list);
        scroll.set_vexpand(true);
        pane.append(&scroll);
        if state.pairs.is_empty() {
            self.split.set_show_content(true);
        } else {
            let paused = state.paused;
            let label = if paused {
                "Resume automatic syncs"
            } else {
                "Pause automatic syncs"
            };
            let toggle = button(label, self, move |ui| {
                ui.perform(async move {
                    call(async move {
                        if paused {
                            agent::resume_automation(&SOCKET).await
                        } else {
                            agent::pause_automation(&SOCKET, None).await
                        }
                    })
                    .await
                    .map(|_| ())
                });
            });
            toggle.set_child(Some(
                &adw::ButtonContent::builder()
                    .icon_name(if paused {
                        "media-playback-start-symbolic"
                    } else {
                        "media-playback-pause-symbolic"
                    })
                    .label(label)
                    .build(),
            ));
            toggle.add_css_class("flat");
            toggle.set_margin_bottom(6);
            pane.append(&toggle);
        }
        self.sidebar.set_content(Some(&pane));
    }
}

#[cfg(test)]
mod tests;
