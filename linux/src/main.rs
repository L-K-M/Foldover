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
    attempt(request).await.map_err(explain)
}

/// `call` with the error kept, for the window to tell why the agent did
/// not answer.
async fn attempt<T: Send + 'static>(
    request: impl Future<Output = Result<T, agent::Error>> + Send + 'static,
) -> Result<T, agent::Error> {
    tokio::spawn(request)
        .await
        .map_err(|error| agent::Error::Io(error.into()))?
}

/// What an error from the agent means for the person.
fn explain(error: agent::Error) -> String {
    match error {
        agent::Error::Remote { message, .. } => message,
        agent::Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            "The background agent is unavailable.".into()
        }
        agent::Error::Timeout => "The agent took too long to reply. Refresh before retrying. Your last request may still finish.".into(),
        other => other.to_string(),
    }
}

/// What the window can ask systemd to do for the agent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AgentAction {
    /// Start it for this login.
    Start,
    /// Stop and start it again, as when it still runs the previous version.
    Restart,
}

impl AgentAction {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "Start agent",
            Self::Restart => "Restart agent",
        }
    }
}

/// Ask systemd for `action`.
async fn ask_systemd(action: AgentAction) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || systemctl(action))
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?
}

/// `systemctl` for the agent's service.
fn systemctl(action: AgentAction) -> std::io::Result<()> {
    match action {
        AgentAction::Start => foldover_host::start_user_agent(),
        AgentAction::Restart => foldover_host::restart_user_agent(),
    }
}

/// Which side an update left behind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Behind {
    /// The agent: restarting it finishes the update.
    Agent,
    /// The window: reopening it finishes the update.
    Window,
    /// The versions do not order, or the agent would not say.
    Unknown,
}

/// The numbers of a dotted version such as `0.3.1`; `None` for other text.
fn version_numbers(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

/// Which of the two an update left behind, by the agent's version.
fn left_behind(agent: Option<&str>) -> Behind {
    let Some(agent) = agent else {
        return Behind::Unknown;
    };
    let (window, agent) = (version_numbers(agent::version()), version_numbers(agent));
    match (window, agent) {
        (Some(window), Some(agent)) if window > agent => Behind::Agent,
        (Some(window), Some(agent)) if window < agent => Behind::Window,
        _ => Behind::Unknown,
    }
}

/// The page shown while the window has nothing else to display.
#[derive(Debug, Eq, PartialEq)]
struct Page {
    icon: &'static str,
    title: String,
    description: String,
    action: Option<AgentAction>,
}

/// Why the agent did not answer, and so what to show and offer for it.
#[derive(Debug, Eq, PartialEq)]
enum AgentProblem {
    /// The window and the agent run different versions, as after an update
    /// replaced one of them. The agent's version, when it would say.
    Versions { agent: Option<String> },
    /// Nothing listens on the socket.
    Away,
    /// The agent is busy and answered too slowly; the next check may succeed.
    Slow,
    /// Anything else, already worded for the person.
    Other(String),
}

impl AgentProblem {
    async fn of(error: agent::Error) -> Self {
        if agent::is_version_mismatch(&error) {
            // The one call an agent of another version still answers.
            let agent = agent::agent_version(&SOCKET).await.ok();
            return Self::Versions { agent };
        }
        match error {
            agent::Error::Io(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                Self::Away
            }
            agent::Error::Timeout => Self::Slow,
            other => Self::Other(explain(other)),
        }
    }

    /// What to say, and whether systemd can fix it. The title also serves
    /// as the banner over a window that still shows its last answer.
    fn page(&self) -> Page {
        let (icon, title, description, action): (&'static str, String, String, Option<AgentAction>) =
            match self {
                Self::Versions { agent } => {
                    let name = agent.as_deref().unwrap_or("another version");
                    let restart = can_start_agent()
                        && !matches!(left_behind(agent.as_deref()), Behind::Window);
                    let (title, todo) = match (left_behind(agent.as_deref()), can_start_agent()) {
                        (Behind::Agent, true) => (
                            "Foldover was updated. Restart the agent to finish the update.",
                            "Restart the agent to finish the update. A sync in progress stops and resumes by itself.",
                        ),
                        (Behind::Window, _) => (
                            "Foldover was updated. Close this window and open it again.",
                            "Close Foldover and open it again to finish the update.",
                        ),
                        (_, false) => (
                            "Foldover was updated. Restart the agent to finish the update.",
                            "Close Foldover and open it again to restart the agent.",
                        ),
                        (_, true) => (
                            "Foldover and its background agent run different versions.",
                            "Restart the agent to finish an update. A sync in progress stops and resumes by itself. If this message stays, close Foldover and open it again.",
                        ),
                    };
                    (
                        "software-update-available-symbolic",
                        title.into(),
                        format!("This window is version {} and the background agent runs {name}.\n\n{todo}", agent::version()),
                        restart.then_some(AgentAction::Restart),
                    )
                }
                Self::Away if can_start_agent() => (
                    "network-offline-symbolic",
                    "The background agent is unavailable.".into(),
                    "The background agent is unavailable.\n\nStart the agent for this login to manage your folders. Scheduled pairs can sync while the window is closed.".into(),
                    Some(AgentAction::Start),
                ),
                Self::Away => (
                    "network-offline-symbolic",
                    "The background agent is unavailable.".into(),
                    "Close Foldover and open it again to restart the agent.".into(),
                    None,
                ),
                Self::Slow => (
                    "content-loading-symbolic",
                    "The agent took longer to reply. Trying again.".into(),
                    "The agent took too long to reply. Foldover keeps checking. Your last request may still finish.".into(),
                    None,
                ),
                Self::Other(message) => (
                    "network-offline-symbolic",
                    "Connect to Foldover".into(),
                    format!("{message}\n\nStart the agent for this login to manage your folders. Scheduled pairs can sync while the window is closed."),
                    can_start_agent().then_some(AgentAction::Start),
                ),
            };
        Page {
            icon,
            title,
            description,
            action,
        }
    }
}

/// Whether the window can ask systemd for the agent. The Flatpak's agent
/// lives and dies with its window.
fn can_start_agent() -> bool {
    cfg!(target_os = "linux") && !sandboxed()
}

/// The main menu, on the header bar of every page.
fn main_menu() -> gtk::MenuButton {
    let items = gio::Menu::new();
    if !sandboxed() {
        items.append(Some("Devices"), Some("win.devices"));
    }
    items.append(Some("Refresh"), Some("win.refresh"));
    items.append(Some("About Foldover"), Some("win.about"));
    gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Main menu")
        .primary(true)
        .menu_model(&items)
        .build()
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
    /// The page shown while no snapshot is there to show.
    page: RefCell<Option<Page>>,
    /// The last answer is on screen although the agent stopped answering.
    stale: Cell<bool>,
    /// What the banner's button does for the agent.
    agent_fix: Cell<Option<AgentAction>>,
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
        bar.pack_end(&main_menu());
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
        // The first answer takes a moment; say so rather than show an empty window.
        detail.set_content(Some(
            &gtk::Spinner::builder()
                .spinning(true)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .hexpand(true)
                .vexpand(true)
                .build(),
        ));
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
            page: RefCell::default(),
            stale: Cell::new(false),
            agent_fix: Cell::default(),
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
        let weak = Rc::downgrade(&ui);
        ui.banner.connect_button_clicked(move |_| {
            if let Some(ui) = weak.upgrade()
                && let Some(action) = ui.agent_fix.get()
            {
                ui.fix_agent(action);
            }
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
                let mut state = self.snapshot.borrow_mut();
                if let Some(state) = state.as_mut()
                    && status != state.status
                {
                    state.status = status;
                    self.show_pair(state);
                }
                return;
            }
        }
        let result = attempt(load(selected)).await;
        if epoch == self.epoch.get() {
            self.display(result).await;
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
                ui.display(attempt(load(ui.selected.get())).await).await;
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

    async fn display(self: &Rc<Self>, result: Result<Snapshot, agent::Error>) {
        let state = match result {
            Ok(state) => state,
            Err(error) => return self.failed(AgentProblem::of(error).await),
        };
        self.page.replace(None);
        self.agent_fix.set(None);
        // Restore the split view after reconnecting. Libadwaita 1.5
        // rejects even the current child if it already has a parent.
        if self.split.parent().is_none() {
            self.win.set_content(Some(&self.split));
        }
        let previous = self.snapshot.borrow();
        let changed = previous
            .as_ref()
            .is_none_or(|s| s.pairs != state.pairs || s.paused != state.paused);
        if changed {
            self.show_sidebar(&state);
        }
        // The banner over the last answer goes with the view it was over.
        let stale = self.stale.replace(false);
        if previous.as_ref() != Some(&state) || stale {
            self.selected.set(state.active);
            self.show_pair(&state);
        }
        drop(previous);
        self.snapshot.replace(Some(state));
    }

    /// The agent did not answer. Keep the last good view and say so in a
    /// banner, so a slow reply does not throw the person off the preview
    /// being read; show a page only while there is nothing else to show.
    fn failed(self: &Rc<Self>, problem: AgentProblem) {
        let page = problem.page();
        self.agent_fix.set(page.action);
        if self.snapshot.borrow().is_some() {
            self.stale.set(true);
            self.banner.set_title(&page.title);
            self.banner
                .set_button_label(page.action.map(AgentAction::label));
            self.banner.set_revealed(true);
            return;
        }
        // Rebuilding the page would drop the keyboard's focus about every
        // five seconds, for as long as the agent is away.
        if self.page.borrow().as_ref() == Some(&page) {
            return;
        }
        self.page.replace(Some(page));
        self.show_page();
    }

    /// Replace the window with the page, until the agent answers again.
    fn show_page(self: &Rc<Self>) {
        let page = self.page.borrow();
        let Some(page) = page.as_ref() else {
            return;
        };
        let view = adw::ToolbarView::new();
        let bar = adw::HeaderBar::new();
        bar.pack_end(&main_menu());
        view.add_top_bar(&bar);
        let status = adw::StatusPage::builder()
            .icon_name(page.icon)
            .title(page.title.as_str())
            .description(glib::markup_escape_text(&page.description))
            .build();
        let actions = horizontal();
        actions.set_halign(gtk::Align::Center);
        actions.append(&button("Try again", self, |ui| ui.refresh(None)));
        if let Some(action) = page.action {
            actions.append(&primary(button(action.label(), self, move |ui| {
                ui.fix_agent(action)
            })));
        }
        status.set_child(Some(&actions));
        view.set_content(Some(&status));
        self.win.set_content(Some(&view));
    }

    /// Start the agent for this login, or restart one that still runs the
    /// previous version, then wait for it to answer.
    fn fix_agent(self: &Rc<Self>, action: AgentAction) {
        self.perform(async move {
            ask_systemd(action).await.map_err(|e| e.to_string())?;
            // Type=simple returns before the agent has bound its socket,
            // and a restart closes the old one before the new one opens.
            let mut last = None;
            for _ in 0..50 {
                match attempt(agent::agent_status(&SOCKET)).await {
                    Ok(_) => return Ok(()),
                    Err(error) => last = Some(error),
                }
                glib::timeout_future(Duration::from_millis(100)).await;
            }
            Err(match last {
                Some(error) if agent::is_version_mismatch(&error) => {
                    "The agent still runs the previous version. systemd restarts only an agent it started. Quit one started from a terminal, start it again, then choose Try again."
                }
                _ => {
                    "The agent did not answer after starting. To see why, run systemctl --user status foldoverd.service in a terminal."
                }
            }
            .to_owned())
        });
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
