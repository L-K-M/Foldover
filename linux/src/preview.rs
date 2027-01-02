use super::{SOCKET, Snapshot, Window, call, editor, history, widgets::*};
use adw::{
    ResponseAppearance::{Destructive, Suggested},
    prelude::*,
};
use foldover_client::{
    self as agent, Automation, PairConfig, PairId, PairSide, PairState, ReviewToken, Schedule,
    Side, SyncAction, SyncConflict, SyncFailure, SyncItem, SyncJob, SyncMode, SyncPreview,
    SyncStatus,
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
                    body.append(&label(&format!(
                        "{} of {} changes applied · {} of {} copied",
                        progress.applied,
                        progress.changes,
                        size(progress.copied),
                        size(progress.bytes)
                    )));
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
                    let removals = removals(preview);
                    let large: Vec<_> = removals.iter().filter(|r| r.large).collect();
                    if !large.is_empty() {
                        let rows = list();
                        for removal in &large {
                            let warning = row(
                                &removal.summary(),
                                &format!(
                                    "They are missing from folder {}. If that is unexpected, check its disk or share before syncing.",
                                    side(removal.missing_from())
                                ),
                            );
                            let image = gtk::Image::from_icon_name("dialog-warning-symbolic");
                            image.add_css_class("warning");
                            warning.add_prefix(&image);
                            rows.append(&warning);
                        }
                        body.append(&rows);
                    }
                    if state.safe_mode.is_none() {
                        let mut message = format!("{}\n\n{summary}", draft.name());
                        for removal in &removals {
                            message.push_str(&format!("\n\n{}.", removal.summary()));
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
                        let (title, action, appearance) = match large.as_slice() {
                            [] if unchanged => {
                                ("Record this sync?".to_owned(), "Sync now", Suggested)
                            }
                            [] => ("Sync these changes?".to_owned(), "Sync now", Suggested),
                            [one] => (one.question(), "Remove and sync", Destructive),
                            _ => (
                                "Remove these items from both folders?".to_owned(),
                                "Remove and sync",
                                Destructive,
                            ),
                        };
                        let run = primary(button("Sync now", self, move |ui| {
                            let title = title.clone();
                            let message = message.clone();
                            let win = ui.win.clone();
                            ui.perform(async move {
                                if confirm(&win, &title, &message, action, appearance).await {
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

/// What a sync removes from one folder, against what that folder holds.
struct Removal {
    from: PairSide,
    removed: u64,
    of: u64,
    /// More than the agent makes without a person's approval.
    large: bool,
}

impl Removal {
    fn missing_from(&self) -> PairSide {
        match self.from {
            PairSide::Left => PairSide::Right,
            PairSide::Right => PairSide::Left,
        }
    }

    fn summary(&self) -> String {
        format!(
            "Removes {} of {} from folder {}",
            self.removed,
            items(self.of),
            side(self.from)
        )
    }

    fn question(&self) -> String {
        format!(
            "Remove {} from folder {}?",
            items(self.removed),
            side(self.from)
        )
    }
}

fn items(count: u64) -> String {
    format!("{count} {}", if count == 1 { "item" } else { "items" })
}

fn removals(plan: &SyncPreview) -> Vec<Removal> {
    [(PairSide::Left, plan.left), (PairSide::Right, plan.right)]
        .into_iter()
        .filter(|(_, counts)| counts.deletions > 0)
        .map(|(from, counts)| Removal {
            from,
            removed: counts.deletions,
            of: counts.paths,
            large: counts.needs_approval,
        })
        .collect()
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
    use super::*;
    use foldover_client::{SyncCounts, SyncDeletions};

    #[test]
    fn removals_name_only_the_folders_that_lose_something() {
        let side = |deletions, paths, needs_approval| SyncDeletions {
            deletions,
            paths,
            needs_approval,
        };
        let plan = SyncPreview {
            items: Vec::new(),
            counts: SyncCounts::default(),
            left: side(0, 154, false),
            right: side(91, 154, true),
            review_token: String::new(),
            pair_revision: 1,
            failures: Vec::new(),
            failure_count: 0,
        };
        let found = removals(&plan);
        let [only] = found.as_slice() else {
            panic!("folder A loses nothing");
        };
        assert!(only.large);
        assert_eq!(only.summary(), "Removes 91 of 154 items from folder B");
        assert_eq!(only.question(), "Remove 91 items from folder B?");
        assert_eq!(only.missing_from(), PairSide::Left);

        // A suddenly empty folder is flagged even when it held one file.
        let plan = SyncPreview {
            right: side(1, 1, true),
            ..plan
        };
        assert_eq!(
            removals(&plan)[0].question(),
            "Remove 1 item from folder B?"
        );
    }
}
