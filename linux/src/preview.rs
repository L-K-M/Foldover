use super::{SOCKET, Snapshot, Window, call, editor, history, widgets::*};
use adw::{
    ResponseAppearance::{Destructive, Suggested},
    prelude::*,
};
use foldover_client::{
    self as agent, Automation, PairConfig, PairId, PairSide, PairState, ReviewToken, Schedule,
    Side, SyncAction, SyncConflict, SyncFailure, SyncItem, SyncJob, SyncMode, SyncPreview,
    SyncProgress, SyncStatus,
};
use gtk::glib;
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Review {
    id: PairId,
    token: ReviewToken,
    left: u64,
    right: u64,
}

impl Review {
    fn new(pair: &PairConfig, plan: &SyncPreview) -> Option<Self> {
        if plan.pair_revision != pair.revision() {
            return None;
        }
        Some(Self {
            id: pair.id(),
            token: plan.review_token.parse().ok()?,
            left: plan.left.deletions,
            right: plan.right.deletions,
        })
    }

    async fn run(self) -> Result<(), String> {
        call(async move {
            agent::start_run(&SOCKET, self.id, self.left, self.right, Some(self.token)).await
        })
        .await
        .map(|_| ())
    }
}

impl Window {
    pub(super) fn show_pair(self: &Rc<Self>, state: &Snapshot) {
        clear(&self.tools);
        clear(&self.actions);
        self.detail.set_reveal_bottom_bars(false);
        self.banner.set_revealed(false);
        let Some(pair) = state
            .pairs
            .iter()
            .find(|p| Some(p.config.id()) == state.active)
        else {
            self.title.set_title("Foldover");
            self.title.set_subtitle("");
            let page = adw::StatusPage::builder()
                .title("Choose two folders")
                .description("Set up a pair to see what will change before you sync.")
                .icon_name("folder-symbolic")
                .build();
            let add = primary(button("New pair", self, |ui| editor::edit(ui, None)));
            add.add_css_class("pill");
            add.set_halign(gtk::Align::Center);
            page.set_child(Some(&add));
            self.detail.set_content(Some(&page));
            return;
        };
        let draft = pair.config.draft();
        let id = pair.config.id();
        self.title.set_title(draft.name());
        self.title.set_subtitle(mode(draft.mode()));
        let working = matches!(state.status, SyncStatus::Working { .. });
        self.pair_menu(pair, &state.status);
        let body = column();
        let roots = list();
        let names = match draft.mode() {
            SyncMode::Sync => ["Folder A", "Folder B"],
            SyncMode::Backup { source: Side::Left } | SyncMode::Mirror { source: Side::Left } => {
                ["Source · A", "Destination · B"]
            }
            _ => ["Destination · A", "Source · B"],
        };
        for (name, root) in names.into_iter().zip([draft.left(), draft.right()]) {
            let location = path(root.as_bytes());
            let item = row(name, &location);
            item.set_subtitle_selectable(true);
            let glyph = if location.starts_with("sftp://") {
                "folder-remote-symbolic"
            } else if location.starts_with("peer://") {
                "computer-symbolic"
            } else {
                "folder-symbolic"
            };
            let icon = gtk::Image::from_icon_name(glyph);
            icon.set_pixel_size(24);
            icon.add_css_class("accent");
            item.add_prefix(&icon);
            roots.append(&item);
        }
        body.append(&roots);
        if draft.unrecorded().is_some() {
            body.append(&label("Replacements in the backup are permanent. The destination keeps no archive and Undo is unavailable."));
        }
        if let Some(safe) = state.safe_mode {
            body.append(&label(&format!(
                "The agent stopped unexpectedly {} times. Syncing is suspended.",
                safe.unclean_stops
            )));
            body.append(&button("Leave safe mode", self, |ui| {
                ui.perform(async { call(agent::leave_safe_mode(&SOCKET)).await.map(|_| ()) });
            }));
        } else if state.paused || pair.automation == Automation::Paused {
            self.banner.set_title(if state.paused {
                "Automatic syncs paused for all pairs"
            } else {
                "Automatic syncs paused for this pair"
            });
            self.banner.set_revealed(true);
        }
        let actions = &self.actions;
        if !working && state.safe_mode.is_none() {
            let preview = button("Preview", self, move |ui| {
                ui.perform(async move {
                    call(async move { agent::start_preview(&SOCKET, id).await })
                        .await
                        .map(|_| ())
                });
            });
            preview.add_css_class("pill");
            preview.set_halign(gtk::Align::End);
            preview.set_hexpand(true);
            if !matches!(&state.status,
                SyncStatus::Previewed { preview } | SyncStatus::NeedsApproval { preview }
                    if Review::new(&pair.config, preview).is_some()
            ) {
                preview.add_css_class("suggested-action");
            }
            actions.append(&preview);
        }
        match &state.status {
            SyncStatus::Idle => body.append(&label(
                "Preview to compare the folders without changing files.",
            )),
            SyncStatus::Working {
                job,
                cancelling,
                progress,
                pair: context,
            } => {
                let action = match job {
                    SyncJob::Preview => "Comparing folders",
                    SyncJob::Run => "Syncing",
                    SyncJob::Undo => "Undoing sync",
                };
                let heading = if *cancelling { "Stopping…" } else { action };
                actions.append(&gtk::Spinner::builder().spinning(true).build());
                actions.append(&label(heading));
                let cancel = button("Cancel", self, move |ui| {
                    ui.perform(async move {
                        call(async move { agent::cancel_sync(&SOCKET, id).await })
                            .await
                            .map(|_| ())
                    });
                });
                cancel.set_sensitive(!cancelling);
                actions.append(&cancel);
                if context.revision != pair.config.revision() {
                    body.append(&label(&format!(
                        "This job is using the previous folders\nA  {}\nB  {}",
                        path(&context.left_root),
                        path(&context.right_root)
                    )));
                }
                if let Some(owner) = &progress.waiting_for {
                    body.append(&label(&format!("Waiting for {owner} to finish.")));
                } else if progress.changes > 0 {
                    let bar = gtk::ProgressBar::new();
                    bar.set_fraction((progress.applied as f64 / progress.changes as f64).min(1.));
                    body.append(&bar);
                    body.append(&label(&applying(progress)));
                } else {
                    body.append(&label(&format!(
                        "{} items found · {} checked",
                        progress.listed, progress.checked
                    )));
                }
            }
            SyncStatus::Previewed { preview } | SyncStatus::NeedsApproval { preview } => {
                if let Some(review) = Review::new(&pair.config, preview) {
                    if matches!(state.status, SyncStatus::NeedsApproval { .. }) {
                        body.append(&label(
                            "Sync stopped for approval. Review this plan before syncing.",
                        ));
                    }
                    let summary = summary(preview);
                    let unchanged = preview.counts == agent::SyncCounts::default()
                        && preview.failure_count == 0;
                    if unchanged {
                        let done = adw::StatusPage::builder()
                            .icon_name("emblem-ok-symbolic")
                            .title("No changes")
                            .description("Sync now records the current state of both folders.")
                            .build();
                        done.add_css_class("compact");
                        body.append(&done);
                    } else {
                        let total = label(&summary);
                        total.add_css_class("heading");
                        total.set_margin_top(8);
                        body.append(&total);
                    }
                    let counts = preview.counts;
                    if state.safe_mode.is_none() {
                        let mut message = format!("{}\n\n{summary}", draft.name());
                        if review.left > 0 || review.right > 0 {
                            message.push_str(&format!(
                                "\n\nRemove {} from folder A and {} from folder B.",
                                review.left, review.right
                            ));
                        }
                        if unchanged {
                            message.push_str("\n\nFoldover will record the current state of both folders. No files need to be copied or removed.");
                        } else if draft.unrecorded().is_some() {
                            message.push_str("\n\nReplaced backup files cannot be recovered.");
                        } else {
                            message.push_str("\n\nReplaced and removed files go to the archive.");
                        }
                        if counts.conflicts > 0 {
                            message.push_str(" Unresolved conflicts stay unchanged.");
                        }
                        let run = primary(button("Sync now", self, move |ui| {
                            let message = message.clone();
                            let win = ui.win.clone();
                            ui.perform(async move {
                                if confirm(
                                    &win,
                                    if unchanged {
                                        "Record this sync?"
                                    } else {
                                        "Sync these changes?"
                                    },
                                    &message,
                                    "Sync now",
                                    Suggested,
                                )
                                .await
                                {
                                    review.run().await?;
                                }
                                Ok(())
                            });
                        }));
                        run.add_css_class("pill");
                        actions.append(&run);
                    }
                    failures(&body, &preview.failures);
                    if !preview.items.is_empty() {
                        self.changes(&body, review, preview);
                    }
                } else {
                    body.append(&label(
                        "This preview is out of date. Preview again to review the current pair.",
                    ));
                }
            }
            SyncStatus::Finished { result } => {
                let outcome = if result.cancelled {
                    "Sync cancelled"
                } else if result.failure_count > 0 {
                    "Sync finished with errors"
                } else {
                    "Sync finished"
                };
                body.append(&label(&format!("{outcome}\n{} copied · {} moved · {} updated · {} archived · {} conflicts · {} failed",
                    result.copied, result.moved, result.updated, result.archived, result.conflicts, result.failure_count)));
                failures(&body, &result.failures);
            }
            SyncStatus::Undone { result } => {
                let outcome = if result.cancelled {
                    "Undo cancelled"
                } else {
                    "Undo finished"
                };
                body.append(&label(&format!("{outcome}\n{} restored · {} archived · {} restored beside newer files · {} left unchanged",
                    result.restored, result.removed, result.beside, result.not_undone_count)));
                failures(&body, &result.not_undone);
            }
            SyncStatus::Failed { message } => body.append(&label(message)),
            SyncStatus::Waiting { side: s } => body.append(&label(&format!(
                "Reconnect folder {} to continue.",
                side(*s)
            ))),
            SyncStatus::Interrupted { resumes, .. } => {
                body.append(&label(if *resumes {
                    "The interrupted sync will resume automatically."
                } else {
                    "Sync was interrupted. Preview again to continue."
                }));
                actions.append(&button("Cancel sync", self, move |ui| {
                    ui.perform(async move {
                        call(async move { agent::cancel_sync(&SOCKET, id).await })
                            .await
                            .map(|_| ())
                    });
                }));
            }
        }
        self.detail
            .set_reveal_bottom_bars(actions.first_child().is_some());
        self.detail.set_content(Some(&scroll(
            &adw::Clamp::builder().maximum_size(900).child(&body).build(),
        )));
    }

    fn pair_menu(self: &Rc<Self>, pair: &PairState, status: &SyncStatus) {
        let id = pair.config.id();
        let revision = pair.config.revision();
        let draft = pair.config.draft();
        let working = matches!(status, SyncStatus::Working { .. });
        let history = icon("document-open-recent-symbolic", "Sync history");
        history.connect_clicked(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_| history::show(&ui, id)
        ));
        self.tools.append(&history);
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Pair options")
            .build();
        let popover = gtk::Popover::new();
        let items = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let add = |b: gtk::Button| {
            b.add_css_class("flat");
            b.connect_clicked(glib::clone!(
                #[weak]
                popover,
                move |_| popover.popdown()
            ));
            items.append(&b);
        };
        let config = pair.config.clone();
        let edit = button("Edit pair", self, move |ui| {
            let draft = config.draft();
            if [draft.left(), draft.right()]
                .iter()
                .any(|root| std::str::from_utf8(root.as_bytes()).is_err())
            {
                error(
                    &ui.win,
                    "This pair has a non-UTF-8 folder name. Edit it with the command line to preserve the original path.",
                );
            } else {
                editor::edit(ui, Some(config.clone()));
            }
        });
        edit.set_sensitive(!working);
        add(edit);
        if draft.options().schedule() != Schedule::Manual || pair.automation == Automation::Paused {
            let paused = pair.automation == Automation::Paused;
            add(button(
                if paused {
                    "Resume schedule"
                } else {
                    "Pause schedule"
                },
                self,
                move |ui| {
                    ui.perform(async move {
                        call(async move {
                            if paused {
                                agent::resume_pair(&SOCKET, id).await
                            } else {
                                agent::pause_pair(&SOCKET, id).await
                            }
                        })
                        .await
                        .map(|_| ())
                    });
                },
            ));
        }
        let config = pair.config.clone();
        add(button("Browse archive", self, move |ui| {
            history::archive(ui, &config)
        }));
        if draft.unrecorded().is_none()
            && matches!(status, SyncStatus::Finished { result } if result.copied > 0 || result.archived > 0)
        {
            let name = draft.name().to_owned();
            let undo = button("Undo last sync", self, move |ui| {
                let message = format!(
                    "Undo the newest sync that changed files in {name}. Created files move to the archive. Replaced files are restored."
                );
                let win = ui.win.clone();
                ui.perform(async move {
                    if confirm(&win, "Undo last sync?", &message, "Undo sync", Destructive).await {
                        call(async move { agent::undo_sync(&SOCKET, id).await }).await?;
                    }
                    Ok(())
                });
            });
            undo.set_sensitive(!working);
            add(undo);
        }
        let name = draft.name().to_owned();
        let remove = button("Remove pair", self, move |ui| {
            let win = ui.win.clone();
            let message = format!(
                "Remove {name} and its sync history from Foldover. Both folders and their files stay in place."
            );
            ui.perform(async move {
                if confirm(&win, "Remove pair?", &message, "Remove pair", Destructive).await {
                    call(async move { agent::remove_pair(&SOCKET, id, revision).await }).await?;
                }
                Ok(())
            });
        });
        remove.set_sensitive(!working);
        remove.add_css_class("destructive-action");
        add(remove);
        popover.set_child(Some(&items));
        menu.set_popover(Some(&popover));
        self.tools.append(&menu);
    }

    fn changes(self: &Rc<Self>, body: &gtk::Box, review: Review, plan: &SyncPreview) {
        let counts = plan.counts;
        let total = counts.copies
            + counts.updates
            + counts.archives
            + counts.conflicts
            + counts.blocked
            + counts.kept
            + counts.moves;
        let choices = gtk::CheckButton::with_label("Only conflicts");
        if counts.conflicts > 0 && counts.conflicts < total {
            body.append(&choices);
        }
        let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&pane);
        let show = glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[weak]
            pane,
            move |filter| {
                clear(&pane);
                let weak = Rc::downgrade(&ui);
                pane.append(&pages(move |after| {
                    let weak = weak.clone();
                    async move {
                        let page = call(async move {
                            agent::sync_items(
                                &SOCKET,
                                review.id,
                                review.token,
                                after.as_deref(),
                                filter,
                            )
                            .await
                        })
                        .await?;
                        let ui = weak.upgrade().ok_or("Window closed")?;
                        let rows = list();
                        for item in &page.items {
                            ui.change(&rows, review, item);
                        }
                        let next = if page.more {
                            page.items.last().map(|i| i.path.clone())
                        } else {
                            None
                        };
                        Ok(Page { rows, next })
                    }
                }));
            }
        );
        show(None);
        choices
            .connect_toggled(move |b| show(b.is_active().then_some(agent::SyncItemKind::Conflict)));
    }

    fn change(self: &Rc<Self>, rows: &gtk::ListBox, review: Review, item: &SyncItem) {
        let title = path(&item.path);
        let entry = row(&title, &describe(item));
        entry.set_title_selectable(true);
        let (glyph, style) = match item.action {
            SyncAction::Copy { to: PairSide::Left } => ("go-previous-symbolic", "accent"),
            SyncAction::Copy {
                to: PairSide::Right,
            } => ("go-next-symbolic", "accent"),
            SyncAction::Archive { .. } => ("package-x-generic-symbolic", "warning"),
            SyncAction::Conflict { .. } => ("dialog-warning-symbolic", "warning"),
            SyncAction::Blocked => ("action-unavailable-symbolic", "error"),
            SyncAction::Move { .. } => ("go-jump-symbolic", "accent"),
            SyncAction::Update { .. } => ("document-edit-symbolic", "accent"),
            SyncAction::Keep => ("emblem-ok-symbolic", "dim-label"),
        };
        let image = gtk::Image::from_icon_name(glyph);
        image.add_css_class(style);
        entry.add_prefix(&image);
        let actions = choices(item.action);
        if !actions.is_empty() {
            let tip = format!("Options for {title}");
            let choose = button("Options", self, {
                let item = item.clone();
                move |ui| {
                    let dialog = adw::AlertDialog::new(Some(&title), Some(&describe(&item)));
                    dialog.add_response("cancel", "Cancel");
                    dialog.set_close_response("cancel");
                    dialog.set_default_response(Some("cancel"));
                    for (index, (name, _)) in actions.iter().enumerate() {
                        dialog.add_response(&index.to_string(), name);
                    }
                    let choices = actions.clone();
                    let bytes = item.path.clone();
                    let win = ui.win.clone();
                    ui.perform(async move {
                        let response = dialog.choose_future(Some(&win)).await;
                        let Ok(index) = response.parse::<usize>() else { return Ok(()) };
                        let choice = choices[index].1;
                        if choice == Choice::Both && !confirm(&win, "Keep both versions?",
                            "Save a copy of folder B’s version beside the file now. The next sync will keep folder A’s version at the original path.",
                            "Keep both", Suggested).await { return Ok(()); }
                        call(async move {
                            match choice {
                                Choice::Keep(side) => agent::resolve_conflict(&SOCKET, review.id, &bytes, side, review.token).await,
                                Choice::Both => agent::keep_both(&SOCKET, review.id, &bytes, review.token).await,
                                Choice::Skip => agent::skip_once(&SOCKET, review.id, &bytes, review.token).await,
                            }
                        }).await.map(|_| ())
                    });
                }
            });
            choose.set_tooltip_text(Some(&tip));
            choose.update_property(&[gtk::accessible::Property::Label(&tip)]);
            if matches!(item.action, SyncAction::Conflict { .. }) {
                choose.set_label("Resolve");
            } else {
                choose.set_icon_name("view-more-symbolic");
                choose.add_css_class("flat");
                choose.add_css_class("circular");
            }
            entry.add_suffix(&choose);
            entry.set_activatable_widget(Some(&choose));
        }
        rows.append(&entry);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Keep(Side),
    Both,
    Skip,
}

fn choices(action: SyncAction) -> Vec<(&'static str, Choice)> {
    let mut options = Vec::new();
    match action {
        SyncAction::Conflict {
            conflict: SyncConflict::NameClash,
        }
        | SyncAction::Blocked
        | SyncAction::Keep
        | SyncAction::Move { .. } => return options,
        SyncAction::Conflict { conflict } => {
            if conflict != SyncConflict::TypeMismatch {
                options.push(("Keep A", Choice::Keep(Side::Left)));
                options.push(("Keep B", Choice::Keep(Side::Right)));
            }
            if conflict == SyncConflict::BothChanged {
                options.push(("Keep both", Choice::Both));
            }
        }
        SyncAction::Copy { to } | SyncAction::Update { to } | SyncAction::Archive { on: to } => {
            options.push((
                if to == PairSide::Left {
                    "Keep A"
                } else {
                    "Keep B"
                },
                Choice::Keep(to.into()),
            ));
        }
    }
    options.push(("Skip once", Choice::Skip));
    options
}

fn describe(item: &SyncItem) -> String {
    match item.action {
        SyncAction::Copy { to } => format!("Copy to {} · {}", side(to), size(item.bytes)),
        SyncAction::Update { to } => format!("Update metadata in {}", side(to)),
        SyncAction::Archive { on } => format!("Archive in {}", side(on)),
        SyncAction::Move { on } => format!(
            "Move in {} from {}",
            side(on),
            path(item.moved_from.as_deref().unwrap_or_default())
        ),
        SyncAction::Blocked => "Waiting for a conflict in a parent folder".into(),
        SyncAction::Keep => "Keep in backup".into(),
        SyncAction::Conflict { conflict } => match conflict {
            SyncConflict::BothChanged => "Conflict · Changed in both folders",
            SyncConflict::DeletedVersusEdited => {
                "Conflict · Deleted in one folder and edited in the other"
            }
            SyncConflict::MetadataOnly => "Conflict · Metadata changed in both folders",
            SyncConflict::NameClash => "Name conflict · Rename one of these files",
            SyncConflict::TypeMismatch => "Conflict · Different file types",
        }
        .into(),
    }
}

fn summary(plan: &SyncPreview) -> String {
    let c = plan.counts;
    let mut parts = Vec::new();
    if c.copies > 0 {
        parts.push(format!("{} to copy ({})", c.copies, size(c.copy_bytes)));
    }
    for (number, kind) in [
        (c.moves, "to move"),
        (c.updates, "to update"),
        (c.archives, "to archive"),
        (c.conflicts, "in conflict"),
        (c.blocked, "blocked"),
        (c.kept, "kept in backup"),
        (plan.failure_count, "could not be checked"),
    ] {
        if number > 0 {
            parts.push(format!("{number} {kind}"));
        }
    }
    if parts.is_empty() {
        "No changes".into()
    } else {
        parts.join(" · ")
    }
}

/// How far applying a plan is, with its speed and the time left once the
/// agent has measured them.
fn applying(progress: &SyncProgress) -> String {
    let mut text = format!(
        "{} of {} changes applied · {} of {} copied",
        progress.applied,
        progress.changes,
        size(progress.copied),
        size(progress.bytes)
    );
    // Keep the counts visible while the agent warms up its estimate, and
    // while another computer's sync holds a folder.
    if progress.rate > 0 && progress.waiting_for.is_none() {
        text.push_str(" · ");
        text.push_str(&rate_text(progress.rate));
        if let Some(seconds) = seconds_left(progress.rate, progress.bytes, progress.copied) {
            text.push_str(&format!(" · about {} left", time_text(seconds)));
        }
    }
    text
}

/// The seconds the data still to copy takes at the speed so far, rounded
/// up, so the time left never reads "0 s" while bytes remain. `None`
/// before the first copy lands, at no speed, and once all data is copied.
fn seconds_left(rate: u64, bytes: u64, copied: u64) -> Option<u64> {
    if rate == 0 || bytes <= copied {
        return None;
    }
    // A part second counts as one; adding to `remaining` first could
    // overflow.
    let remaining = bytes - copied;
    Some(remaining / rate + u64::from(!remaining.is_multiple_of(rate)))
}

/// A speed with its unit promoted just under each rounded boundary, so it
/// never reads "1000 kB/s".
fn rate_text(bytes_per_second: u64) -> String {
    const KILOBYTE: f64 = 1_000.0;
    const MEGABYTE: f64 = KILOBYTE * KILOBYTE;
    const GIGABYTE: f64 = MEGABYTE * KILOBYTE;
    const PROMOTION: f64 = 0.9995;
    let rate = bytes_per_second as f64;
    if rate >= GIGABYTE * PROMOTION {
        format!("{:.2} GB/s", rate / GIGABYTE)
    } else if rate >= MEGABYTE * PROMOTION {
        format!("{:.1} MB/s", rate / MEGABYTE)
    } else if rate >= KILOBYTE * PROMOTION {
        format!("{:.0} kB/s", rate / KILOBYTE)
    } else {
        format!("{:.0} B/s", rate)
    }
}

/// A duration in the units read at a glance: seconds up to a minute, then
/// minutes with seconds until ten, then plain minutes, then hours.
fn time_text(seconds: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    if seconds >= HOUR {
        let minutes = (seconds % HOUR) / MINUTE;
        let hours = seconds / HOUR;
        return if minutes == 0 {
            format!("{hours} h")
        } else {
            format!("{hours} h {minutes} min")
        };
    }
    if seconds >= 10 * MINUTE {
        return format!("{} min", seconds / MINUTE);
    }
    if seconds >= MINUTE {
        let rest = seconds % MINUTE;
        return if rest == 0 {
            format!("{} min", seconds / MINUTE)
        } else {
            format!("{} min {rest} s", seconds / MINUTE)
        };
    }
    format!("{seconds} s")
}

pub(super) fn failures(body: &gtk::Box, failures: &[SyncFailure]) {
    if failures.is_empty() {
        return;
    }
    let rows = list();
    for failure in failures {
        rows.append(&row(&path(&failure.path), &failure.message));
    }
    body.append(&rows);
}

#[cfg(test)]
mod tests {
    use super::{applying, rate_text, seconds_left, time_text};
    use crate::widgets::size;
    use foldover_client::SyncProgress;

    fn measured(rate: u64, bytes: u64, copied: u64) -> SyncProgress {
        SyncProgress {
            rate,
            bytes,
            copied,
            ..SyncProgress::default()
        }
    }

    #[test]
    fn the_time_left_counts_a_part_second_and_never_reads_zero() {
        assert_eq!(seconds_left(10, 100, 0), Some(10));
        assert_eq!(seconds_left(3, 100, 0), Some(34));
        assert_eq!(seconds_left(10, 100, 95), Some(1));
        for (rate, bytes, copied) in [(0, 100, 0), (10, 100, 100), (10, 100, 150), (10, 0, 0)] {
            assert_eq!(
                seconds_left(rate, bytes, copied),
                None,
                "{rate} {bytes} {copied}"
            );
        }
        // The largest transfer overflows nothing. u64::MAX divides by 3, so
        // the byte below it leaves the part second to round up.
        assert_eq!(seconds_left(1, u64::MAX, 0), Some(u64::MAX));
        assert_eq!(seconds_left(3, u64::MAX, 0), Some(u64::MAX / 3));
        assert_eq!(
            seconds_left(3, u64::MAX - 1, 0),
            Some((u64::MAX - 1) / 3 + 1)
        );
    }

    #[test]
    fn speeds_promote_their_unit_at_rounded_boundaries() {
        for (rate, text) in [
            (0, "0 B/s"),
            (999, "999 B/s"),
            (1_000, "1 kB/s"),
            (999_499, "999 kB/s"),
            (999_500, "1.0 MB/s"),
            (12_345_678, "12.3 MB/s"),
            (999_499_999, "999.5 MB/s"),
            (999_500_000, "1.00 GB/s"),
            (1_234_567_890, "1.23 GB/s"),
        ] {
            assert_eq!(rate_text(rate), text, "{rate}");
        }
    }

    #[test]
    fn durations_use_the_units_read_at_a_glance() {
        for (seconds, text) in [
            (0, "0 s"),
            (59, "59 s"),
            (60, "1 min"),
            (75, "1 min 15 s"),
            (599, "9 min 59 s"),
            (600, "10 min"),
            (659, "10 min"),
            (3599, "59 min"),
            (3600, "1 h"),
            (3660, "1 h 1 min"),
            (5400, "1 h 30 min"),
            (7200, "2 h"),
        ] {
            assert_eq!(time_text(seconds), text, "{seconds}");
        }
    }

    #[test]
    fn the_progress_line_waits_for_a_measured_speed() {
        let counts = |copied, bytes| {
            format!(
                "0 of 0 changes applied · {} of {} copied",
                size(copied),
                size(bytes)
            )
        };
        let mut progress = measured(0, 2_000_000, 0);
        assert_eq!(applying(&progress), counts(0, 2_000_000));

        progress.rate = 5_000_000;
        progress.copied = 1_000_000;
        assert_eq!(
            applying(&progress),
            format!(
                "{} · 5.0 MB/s · about 1 s left",
                counts(1_000_000, 2_000_000)
            )
        );

        // Another computer's sync holds a folder: the speed says nothing
        // about the wait.
        progress.waiting_for = Some("Studio".into());
        assert_eq!(applying(&progress), counts(1_000_000, 2_000_000));

        // Everything copied: no time left to promise.
        progress.waiting_for = None;
        progress.copied = progress.bytes;
        assert_eq!(
            applying(&progress),
            format!("{} · 5.0 MB/s", counts(2_000_000, 2_000_000))
        );
    }
}
